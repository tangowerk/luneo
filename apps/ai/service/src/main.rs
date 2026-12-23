//! luneo-mind: luneo's AI without a window. It talks to the providers (HTTP, the Claude Code CLI), fetches their keys, keeps the
//! conversations and runs a request's rounds. What the model wants done it can only ask luneod for, which checks it, asks the
//! user where needed, runs it and keeps the undo.
//!
//! luneod starts it as its child and that pipe is the only way in: its tool calls need no grant (the request was the
//! permission), so no other program may send them. JSON lines.
//!
//! In: `config {ai, settings, wm, tools, image_tools, luneo}` (at the start and on a change), `ask {req, text, dry_run, headless, new,
//! snapshot, image: {png, ocr, w, h}, context: {tags, text}}`, `result {call, content, error, images, more, stop, step}`, `step
//! {session, effect, ok, irreversible}` (a luneo tool Claude Code called), `cancel {why}`, `restore`, `new_chat`, `open_chat {id}`,
//! `delete_chat {id}`, `delete_all {req}`, `count {req}`, `history {req}`, `keys
//! {req, providers}`, `models {req, provider}`, `once {req, provider, system, prompt}`, `store_key {req, provider, key}`.
//!
//! Out: `state {…}` (mind.rs), `run {call, session, turn, tool, args, dry_run, headless}`, `process {pid, start, session}`,
//! `gone {pid}`, `done {session, …}`, `reply {req, ok, error, data}`.

mod chatlog;
mod claude;
mod llm;
mod mind;
mod models;
mod once;
mod prompt;
mod secret;
mod worker;

use std::io::{BufRead, Write};
use std::sync::mpsc::{RecvTimeoutError, channel};

use serde_json::Value;

/// What happens to the loop.
pub enum Ev {
    /// A line from luneod.
    Line(Value),
    /// luneod is gone.
    End,
    Worker(worker::Event),
    /// A line of the `claude -p` with this number, and its end.
    Claude(u64, Value),
    ClaudeEnd(u64),
    /// An answer for luneod, made on a thread of its own.
    Reply(Value),
}

/// Says `v` to luneod.
pub fn emit(v: &Value) {
    let mut o = std::io::stdout().lock();
    let _ = writeln!(o, "{v}").and_then(|_| o.flush());
}

fn main() {
    let (tx, rx) = channel::<Ev>();
    let t = tx.clone();
    std::thread::spawn(move || {
        for l in std::io::stdin().lock().lines().map_while(Result::ok) {
            match serde_json::from_str(&l) {
                Ok(v) => {
                    if t.send(Ev::Line(v)).is_err() {
                        return;
                    }
                }
                Err(e) => eprintln!("luneo-mind: {e}"),
            }
        }
        let _ = t.send(Ev::End);
    });
    let mut mind = mind::Mind::new(tx);
    loop {
        let ev = match mind.due() {
            Some(d) => rx.recv_timeout(d),
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
        };
        match ev {
            Ok(Ev::Line(v)) => mind.line(v),
            Ok(Ev::End) | Err(RecvTimeoutError::Disconnected) => break,
            Ok(Ev::Worker(e)) => mind.worker(e),
            Ok(Ev::Claude(seq, v)) => mind.claude_said(seq, v),
            Ok(Ev::ClaudeEnd(seq)) => mind.claude_ended(seq),
            Ok(Ev::Reply(v)) => emit(&v),
            Err(RecvTimeoutError::Timeout) => {}
        }
        mind.timers();
    }
    mind.end();
}
