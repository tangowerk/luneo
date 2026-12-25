//! What the AI's window (`apps/ai/window`, luneo-ai) gets from luneod: the conversation as it changes (the `ai` event), and
//! what it asks for (`app.chat`): the context the user may attach, the history, the models.

use serde_json::{Value as Json, json};

use super::{Along, Picture, WINDOW};
use crate::app::App;

/// The chips' order: last app, clipboard, marked text.
const APP: usize = 0;
const CLIP: usize = 1;
const SEL: usize = 2;

/// Longest text taken from the clipboard or the marked text.
const MAX_CHARS: usize = 8_000;

#[derive(Default)]
pub struct State {
    /// A picture waiting for the next question.
    attached: Option<Picture>,
    /// Which context chips are on: off until clicked, and again after a question.
    on: [bool; 3],
    /// What was typed in the panel's search before it came here.
    draft: Option<String>,
    /// What went wrong last.
    pub note: Option<String>,
}

pub fn focused(app: &App) -> bool {
    let st = &app.core.wm;
    st.windows.iter().any(|w| w.id == st.focus.0 && w.app_id == WINDOW)
}

/// The app used before this window: its address and name.
pub fn last_app(app: &App) -> Option<(String, String)> {
    let w = crate::wmc::recent_window(&app.core.wm, |a| a != WINDOW)?;
    // The app's name, a website app's title, not a raw id (os-tester 0.7.0 F8: "chrome-iokb…").
    let named = app.ui.search.apps.for_class(&w.app_id).map(|e| e.name.clone()).filter(|n| !n.is_empty());
    let label = match named {
        Some(n) => n,
        None if w.app_id.is_empty() || w.app_id.starts_with("chrome-") || w.app_id.starts_with(crate::pages::APP_ID_PREFIX) => w.title.clone(),
        None => w.app_id.clone(),
    };
    Some((crate::wmc::addr(w.id), label))
}

/// The same for the model, while this window has the focus.
pub(super) fn before(app: &App) -> Option<String> {
    let (addr, name) = last_app(app).filter(|_| focused(app))?;
    Some(format!("{name} ({addr})"))
}

/// What a question can take along: (index, label, on).
fn chips(app: &App) -> Vec<(usize, String, bool)> {
    let on = app.core.ai.win.on;
    let mut v = Vec::new();
    if let Some((_, label)) = last_app(app) {
        v.push((APP, label, on[APP]));
    }
    if crate::clipboard::has_context_text(app, false) {
        v.push((CLIP, "Clipboard".to_string(), on[CLIP]));
    }
    if crate::clipboard::has_context_text(app, true) {
        v.push((SEL, "Marked text".to_string(), on[SEL]));
    }
    v
}

// ---- opening it ----

/// Shows the window (`panel.show` with mode ai, a long answer of a spoken question, a picture to ask about).
pub fn open(app: &mut App) {
    let Some(m) = crate::optional::by_mode("ai") else { return };
    if let Err(e) = crate::optional::show(app, m, false, false) {
        eprintln!("luneod: {}", e.message);
    }
    tell(app, usize::MAX);
}

/// Super+I: over a focused app that app's picture is on.
pub fn open_over(app: &mut App) {
    if app.core.wm.focus.0 != 0 && !focused(app) {
        app.core.ai.win.on[APP] = true;
    }
    open(app);
}

/// From the panel's search, with what is typed there.
pub fn open_with(app: &mut App, draft: &str) {
    app.core.ai.win.draft = Some(draft.trim().to_string()).filter(|d| !d.is_empty());
    open(app);
}

/// Asks `text` (with a picture that waits for a question) and shows the window.
pub fn ask(app: &mut App, text: &str) -> Result<(), String> {
    let picture = app.core.ai.win.attached.take();
    super::ask_with(app, text, false, false, false, Along { picture, ..Along::default() })?;
    open(app);
    Ok(())
}

/// A picture for the next question.
pub fn attach(app: &mut App, p: Picture) {
    app.core.ai.win.attached = Some(p);
    tell(app, usize::MAX);
}

// ---- telling it ----

fn view(app: &App, from: usize) -> Json {
    let a = &app.core.ai;
    let by = super::provider_label(app);
    let mut v = json!({
        "ready": by.is_ok(), "by": by.unwrap_or_else(|e| e), "busy": super::is_busy(app), "undo": super::can_undo(app), "note": a.win.note,
        "chips": chips(app), "picture": a.win.attached.as_ref().map(|p| [p.2.0, p.2.1]), "draft": a.win.draft.is_some(),
        "chat": null, "waits": null, "count": 0, "from": 0, "turns": [],
    });
    // `luneo ask` in a terminal is none of the window's.
    if let Some(s) = a.session.as_ref().filter(|s| s.chat.is_some()) {
        let from = from.min(s.turns.len());
        v["chat"] = json!(s.chat);
        v["waits"] = json!(s.waits());
        v["count"] = json!(s.turns.len());
        v["from"] = json!(from);
        v["turns"] = s.turns[from..].iter().map(super::Turn::json).collect();
    }
    v
}

/// The `ai` event, with the turns from number `from` on: only clients that asked for just this get it.
pub fn tell(app: &mut App, from: usize) {
    if crate::ipc::wants_only(app, "ai") {
        let v = view(app, from);
        crate::ipc::tell_only(app, "ai", v);
    }
}

// ---- what it asks for ----

/// `app.chat` {do, …}. None: `reply` is called later.
pub fn call(app: &mut App, p: &Json, reply: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Option<Result<Json, String>> {
    let text = |k: &str| p[k].as_str().unwrap_or("");
    let ok = || Some(Ok(json!({})));
    match text("do") {
        // It is new, or it missed something.
        "state" => {
            super::restore(app);
            return Some(Ok(view(app, 0)));
        }
        // It got the keyboard: what is to be attached may have changed, and what the search passed on is its now.
        "focus" => {
            // The toast about the answer has done its job.
            if app.core.items.remove("luneo-chat").is_some() {
                app.items_changed(None);
            }
            let draft = app.core.ai.win.draft.take();
            let mut v = view(app, usize::MAX);
            v["draft"] = json!(draft);
            return Some(Ok(v));
        }
        "send" => return send(app, text("text").to_string(), reply),
        "chip" => {
            let i = p["i"].as_u64().unwrap_or(9) as usize;
            if chips(app).iter().any(|c| c.0 == i) {
                app.core.ai.win.on[i] ^= true;
            }
        }
        "drop" => app.core.ai.win.attached = None,
        "cancel" => super::cancel(app),
        "undo" => {
            if !super::can_undo(app) {
                return Some(Err("something else changed since: undo it from the panel".into()));
            }
            let r = crate::actions::undo(app, false).map(|r| json!({ "note": format!("undone: {}", r.effect) })).map_err(|e| e.message);
            tell(app, usize::MAX);
            return Some(r);
        }
        "new" => super::new_chat(app),
        "delete" => super::delete_chat(app, text("id")),
        "open" => return super::request(app, json!({ "cmd": "open_chat", "id": text("id") }), reply).err().map(Err),
        "history" => return super::request(app, json!({ "cmd": "history" }), reply).err().map(Err),
        "models" => return Some(Ok(models(app))),
        "model" => {
            if let Err(e) = crate::setup_ai::choose_model(app, text("provider"), text("model")) {
                return Some(Err(e));
            }
        }
        "setup" => {
            let call = luneo_proto::Call { name: "panel.show".into(), params: json!({ "mode": "setup", "page": "ai" }) };
            return Some(crate::actions::run(app, call, false, false, true).map(|_| json!({})).map_err(|e| e.message));
        }
        w => return Some(Err(format!("no {w:?}"))),
    }
    tell(app, usize::MAX);
    ok()
}

/// Every provider's models; `more`: one is still being asked for its list (the `ai` event tells when it came).
fn models(app: &mut App) -> Json {
    let ai = &app.core.config.ai;
    let active = ai.active().map(|(n, p)| (n.to_string(), p.model.clone()));
    let providers: Vec<(String, String)> = ai.providers.iter().map(|(n, p)| (n.clone(), p.model.clone())).collect();
    let (mut list, mut fetch) = (Vec::new(), None);
    for (name, chosen) in providers {
        let mut models = match crate::setup_ai::known_models(app, &name) {
            Some(r) => r.unwrap_or_default(),
            None => {
                fetch.get_or_insert(name.clone());
                Vec::new()
            }
        };
        if !chosen.is_empty() && !models.contains(&chosen) {
            models.insert(0, chosen.clone());
        }
        // The provider's chosen model first.
        models.sort_by_key(|m| *m != chosen);
        for m in models {
            let on = active.as_ref().is_some_and(|(n, am)| *n == name && *am == m);
            list.push(json!({ "provider": name, "model": m, "on": on }));
        }
    }
    // One at a time: the next when this one came.
    if let Some(n) = &fetch {
        crate::setup_ai::fetch_models_for(app, n);
    }
    json!({ "models": list, "more": fetch.is_some() })
}

/// A provider's list came (or didn't).
pub fn models_arrived(app: &mut App) {
    if crate::ipc::wants_only(app, "ai") {
        crate::ipc::tell_only(app, "ai", json!({ "models": true }));
    }
}

struct Gather {
    text: String,
    /// Chips still to read.
    want: Vec<usize>,
    along: Along,
}

/// A question from the window: what its chips name is read and attached first.
fn send(app: &mut App, text: String, reply: impl FnOnce(&mut App, Result<Json, String>) + 'static) -> Option<Result<Json, String>> {
    if text.trim().is_empty() {
        return Some(Err("nothing to ask".into()));
    }
    let want = chips(app).iter().filter(|c| c.2).map(|c| c.0).collect();
    let w = &mut app.core.ai.win;
    w.on = [false; 3];
    let along = Along { picture: w.attached.take(), ..Along::default() };
    next(app, Gather { text, want, along }, Box::new(reply));
    None
}

type Reply = Box<dyn FnOnce(&mut App, Result<Json, String>)>;

fn next(app: &mut App, mut g: Gather, reply: Reply) {
    let Some(i) = g.want.pop() else {
        let r = super::ask_with(app, &g.text, false, false, false, g.along).map(|_| json!({}));
        return reply(app, r);
    };
    if i != APP {
        let primary = i == SEL;
        return crate::clipboard::read_context_text(app, primary, move |app, t| {
            if let Some(t) = t {
                let t: String = t.chars().take(MAX_CHARS).collect();
                let (tag, what) = if primary { ("marked text", "Text the user marked") } else { ("clipboard", "The user's clipboard") };
                g.along.tags.push(tag.into());
                push(&mut g.along.text, format!("{what}:\n```\n{t}\n```"));
            }
            next(app, g, reply);
        });
    }
    let Some((addr, label)) = last_app(app) else { return next(app, g, reply) };
    let shot = move |app: &mut App, r: Result<Picture, String>| {
        match r {
            // A picture taken on purpose goes before the app's.
            Ok(p) if g.along.picture.is_none() => {
                g.along.picture = Some(p);
                g.along.tags.push(label.clone());
                push(&mut g.along.text, format!("The attached picture is the window of the app {label}."));
            }
            Ok(_) => {}
            Err(e) => app.core.ai.win.note = Some(format!("no picture of {label}: {e}")),
        }
        next(app, g, reply);
    };
    let got = Box::new(move |app: &mut App, r: Result<crate::capture::wl::Shot, String>| match r {
        Ok(s) => crate::capture::out::prepare_for_ai(app, s, shot),
        Err(e) => shot(app, Err(e)),
    });
    crate::capture::wl::grab(app, crate::capture::wl::Source::Window(addr), false, got);
}

fn push(all: &mut String, s: String) {
    if !all.is_empty() {
        all.push_str("\n\n");
    }
    all.push_str(&s);
}
