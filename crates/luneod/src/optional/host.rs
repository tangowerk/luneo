//! What luneod does for the apps' programs: `app.…` methods on its socket (docs/apps.md). Each names its app; one that
//! is off gets nothing. Texts for the AI and from speech are passed on, never logged.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use luneo_proto::{Error, code};
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::{Manifest, on, run, setting, settings, tell};
use crate::app::App;

/// A toast of an app: a line a `run` action prints, or `app.toast`.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
pub(super) struct Toast {
    /// A later one with the same tag replaces it.
    #[serde(default)]
    tag: Option<String>,
    title: String,
    #[serde(default)]
    body: String,
    /// Icon name or image file.
    #[serde(default)]
    icon: String,
    /// The freedesktop category (`im.received`).
    #[serde(default)]
    category: Option<String>,
    /// The first one is the click on the toast itself.
    #[serde(default)]
    buttons: Vec<Button>,
    /// A field to answer in.
    #[serde(default)]
    reply: Option<Reply>,
}

/// `send` goes to the service; `action` is one of the app's actions.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Button {
    label: String,
    #[serde(default)]
    send: Option<Json>,
    #[serde(default)]
    action: Option<String>,
    #[serde(default)]
    params: Json,
}

/// The answer goes to the service as `text` of `send`.
#[derive(Deserialize, Debug, Clone)]
#[serde(deny_unknown_fields)]
struct Reply {
    label: String,
    send: Json,
}

#[derive(Default)]
pub struct State {
    /// Toasts by number: whose they are, and what they said.
    toasts: HashMap<u32, (&'static str, Toast)>,
    /// Apps with a `run` action at work.
    pub(super) running: HashSet<&'static str>,
    /// The settings an app's service was told last.
    pub(super) settings: HashMap<&'static str, Json>,
    /// The lasting connections to services.
    pub(super) links: HashMap<&'static str, super::link::Link>,
}

pub(super) fn toast(app: &mut App, m: &'static Manifest, t: Toast) {
    // Switched off meanwhile; or the app has a setting `notify` and it is off.
    if !super::is_on(&m.id) || setting(app, m, "notify") == Some(json!(false)) {
        return;
    }
    let key = |i: usize| if i == 0 { "default".to_string() } else { format!("b{i}") };
    let req = crate::notify::Request {
        app: m.name.clone(),
        summary: t.title.clone(),
        body: crate::notify::markup::escape(&t.body),
        actions: t.buttons.iter().enumerate().map(|(i, b)| (key(i), b.label.clone())).collect(),
        tag: t.tag.as_ref().map(|x| format!("{}:{x}", m.id)),
        icon: t.icon.clone(),
        category: t.category.clone(),
        reply: t.reply.as_ref().map(|r| r.label.clone()),
        ..Default::default()
    };
    let nid = crate::notify::notify(app, req);
    let toasts = &mut app.core.optional.toasts;
    if t.tag.is_some() {
        toasts.retain(|_, (id, o)| *id != m.id || o.tag != t.tag);
    }
    toasts.insert(nid, (&m.id, t));
    // Long gone notifications are forgotten.
    if toasts.len() > 200 {
        let min = toasts.keys().copied().max().unwrap_or(0).saturating_sub(100);
        toasts.retain(|n, _| *n > min);
    }
}

/// The app of a toast (None: not ours) while it is on, and the toast.
fn ours(app: &App, nid: u32) -> Option<(Option<&'static Manifest>, Toast)> {
    let (id, t) = app.core.optional.toasts.get(&nid)?;
    Some((on().find(|m| m.id == *id), t.clone()))
}

/// A click on one of the notifications above. False: not ours.
pub fn clicked(app: &mut App, nid: u32, key: &str) -> bool {
    let Some((m, t)) = ours(app, nid) else { return false };
    let i = key.strip_prefix('b').and_then(|n| n.parse().ok()).unwrap_or(0usize);
    let (Some(b), Some(m)) = (t.buttons.get(i).cloned(), m) else { return true };
    if let Some(v) = b.send {
        tell(app, m, v);
    }
    if let Some(a) = b.action.and_then(|n| m.actions.iter().find(|a| a.name == n))
        && let Err(e) = run(app, m, a, b.params, false)
    {
        eprintln!("luneod: {}: {}", m.id, e.message);
    }
    true
}

/// An answer typed into one of the notifications above. False: not ours.
pub fn replied(app: &mut App, nid: u32, text: &str) -> bool {
    let Some((m, t)) = ours(app, nid) else { return false };
    if let (Some(m), Some(r)) = (m, t.reply) {
        let mut v = r.send;
        v["text"] = json!(text);
        tell(app, m, v);
    }
    true
}

fn front(app: &mut App) -> Json {
    let output = crate::wmc::active_output(app);
    let id = app.core.wm.focus.0;
    let w = crate::wmc::window(&app.core.wm, id).filter(|w| !w.app_id.is_empty()).cloned();
    let Some(w) = w else { return json!({ "output": output }) };
    let key = crate::appinfo::notes::app_key_now(app, id);
    if key == crate::appinfo::notes::GENERAL {
        return json!({ "output": output });
    }
    let name = if crate::appinfo::notes::is_dir(&key) { key.clone() } else { crate::frame::name_of(app, &w) };
    json!({ "key": key, "name": name, "output": output })
}

/// The `app.…` methods. None: answered later.
pub fn ipc(app: &mut App, client: u64, id: u64, method: &str, p: Json) -> Option<Result<Json, Error>> {
    let failed = |e: String| Error::new(code::FAILED, e);
    // The theme is anybody's: luneo's own windows that are no feature ask for it too.
    let who = p["app"].as_str().unwrap_or("");
    let m = on().find(|m| m.id == who);
    if method == "app.hello" {
        let mut v = json!({ "theme": crate::capture::edit::theme_args(app) });
        if let Some(m) = m {
            v["settings"] = settings(&app.core.config, m);
            // What can be asked for: the AI chosen for this app, speech to text.
            v["ai"] = json!(app.core.config.ai.for_fn(&m.id).map(|(n, _)| n));
            v["speech"] = json!(crate::dictate::on() && !crate::guest());
        }
        return Some(Ok(v));
    }
    if let Some(r) = super::windows::ipc(app, client, method, &p) {
        return Some(r);
    }
    let Some(m) = m else { return Some(Err(Error::new(code::UNAVAILABLE, format!("no app {who:?}, or it is switched off")))) };
    let text = |k: &str| p[k].as_str().unwrap_or("").to_string();
    let later = move |app: &mut App, r: Result<String, String>| {
        crate::ipc::reply(app, client, id, r.map(|t| json!({ "text": t })).map_err(failed));
    };
    // What the user has in front, for a quick note: {key, name, output}
    if method == "app.front" && m.id == crate::appinfo::notes::ID {
        return Some(crate::agentshell::needs_all(app, client, method).map(|()| front(app)));
    }
    let r = match method {
        // {title, multiple} → {files}
        "app.pick" => {
            let done = move |app: &mut App, paths: Vec<PathBuf>| {
                crate::ipc::reply(app, client, id, Ok(json!({ "files": paths })));
            };
            crate::filechooser::ask(app, &text("title"), &m.name, p["multiple"] == true, Box::new(done));
            return None;
        }
        // {toast}
        "app.toast" => serde_json::from_value::<Toast>(p["toast"].clone()).map(|t| toast(app, m, t)).map_err(|e| e.to_string()),
        // {tag}: takes it away
        "app.untoast" => {
            let tag = p["tag"].as_str();
            let nids: Vec<u32> = app.core.optional.toasts.iter().filter(|(_, (i, t))| *i == m.id && t.tag.as_deref() == tag).map(|(n, _)| *n).collect();
            for n in nids {
                app.core.optional.toasts.remove(&n);
                crate::notify::close(app, n, crate::notify::DISMISSED);
            }
            Ok(())
        }
        // What `publish.json` holds, only in luneod's memory: for what must not be on the disk in the clear
        "app.publish" => serde_json::from_value(p["publish"].clone()).map(|v| super::push(app, m, v)).map_err(|e| e.to_string()),
        // {system, prompt, for} → {text}: one question without tools; `for`: another function of Setup → AI
        "app.ai" => match crate::ai::once(app, p["for"].as_str().unwrap_or(&m.id), text("system"), text("prompt"), later) {
            Ok(()) => return None,
            Err(e) => Err(e),
        },
        // {do, …}: the AI's window (ai/window.rs)
        "app.chat" if m.id == "ai" => {
            let later = move |app: &mut App, r: Result<Json, String>| crate::ipc::reply(app, client, id, r.map_err(failed));
            return crate::ai::window::call(app, &p, later).map(|r| r.map_err(failed));
        }
        // {path} → {text}: speech in an audio file
        "app.transcribe" => match crate::dictate::transcribe_file(app, text("path").into(), later) {
            Ok(()) => return None,
            Err(e) => Err(e),
        },
        // The focused monitor → {path}; not while the screen is locked
        "app.screenshot" => {
            screenshot(app, move |app, r| {
                crate::ipc::reply(app, client, id, r.map(|p| json!({ "path": p })).map_err(failed));
            });
            return None;
        }
        // {monitor, w, h} → {path, w, h}: an agent's test monitor, for the window of the sessions
        "app.picture" => {
            let size = |k: &str| p[k].as_u64().unwrap_or(0) as u32;
            crate::agents::picture::take(app, &text("monitor"), size("w"), size("h"), move |app, r| crate::ipc::reply(app, client, id, r.map_err(failed)));
            return None;
        }
        // {do, view, …}: the window of what an agent shows (agents/views.rs)
        "app.view" if m.id == "agents" => return Some(crate::agents::views::ipc(app, client, &p).map_err(failed)),
        // {params}: shows the window
        "app.open" => {
            super::open(app, m, p["params"].as_object().unwrap_or(&Default::default()));
            Ok(())
        }
        // Setup → Features
        "app.setup" => {
            let call = luneo_proto::Call { name: "panel.show".into(), params: json!({ "mode": "setup", "page": "optional" }) };
            crate::actions::run(app, call, false, false, true).map(drop).map_err(|e| e.message)
        }
        _ => return Some(Err(Error::new(code::UNKNOWN_METHOD, format!("no method {method:?}")))),
    };
    Some(r.map(|()| json!({})).map_err(|e| Error::new(code::FAILED, e)))
}

/// Like a file pasted into a chat: in luneo's cache, which is swept.
fn screenshot(app: &mut App, done: impl FnOnce(&mut App, Result<PathBuf, String>) + 'static) {
    if crate::lock::is_locked(app) {
        return done(app, Err("the screen is locked".into()));
    }
    let Some(out) = crate::wmc::active_output(app).or_else(|| app.output_names().into_iter().next()) else { return done(app, Err("no monitor".into())) };
    let save = move |app: &mut App, r: Result<_, String>| {
        let file = r.and_then(|s| crate::capture::out::png(&s)).and_then(|png| {
            let cache = std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from);
            let dir = cache.unwrap_or_else(|| PathBuf::from(std::env::var_os("HOME").unwrap_or_default()).join(".cache")).join("luneo/pasted");
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
            let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            let p = dir.join(format!("screenshot-{now}.png"));
            std::fs::write(&p, png).map_err(|e| e.to_string())?;
            Ok(p)
        });
        done(app, file);
    };
    crate::capture::wl::grab(app, crate::capture::wl::Source::Output(out), false, Box::new(save));
}
