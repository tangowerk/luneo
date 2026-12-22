//! Setup → AI (B-120): the models luneo asks. One row per `[ai.providers]` entry (type, model,
//! key, a test), adding one from a preset (local servers and the common cloud APIs), and which
//! provider each function uses (`ai.provider` for the panel and as the default, `ai.digest`,
//! `ai.chats`, `ai.phone`). Everything goes through `config.set`/`config.unset` (journal, undo).
//!
//! API keys stay in the Secret Service (`service=luneo provider=<name>`): `k` opens the panel's
//! hidden input for one. Model lists come from the provider (`GET …/models`) on a thread.

use std::collections::HashMap;
use std::time::Instant;

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::config::ProviderCfg;
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// (name, label, type, url, model, needs a key)
pub const PRESETS: &[(&str, &str, &str, &str, &str, bool)] = &[
    ("ollama", "Ollama on this computer", "openai", "http://127.0.0.1:11434/v1", "", false),
    ("local", "llama.cpp or another OpenAI-compatible server", "openai", "http://127.0.0.1:8080/v1", "", false),
    ("claude", "Claude Code (your own login)", "claude-code", "", "sonnet", false),
    ("anthropic", "Anthropic API", "anthropic", "https://api.anthropic.com", "claude-sonnet-5-5", true),
    ("openai", "OpenAI", "openai", "https://api.openai.com/v1", "", true),
    ("gemini", "Google Gemini", "openai", "https://generativelanguage.googleapis.com/v1beta/openai", "", true),
    ("mistral", "Mistral", "openai", "https://api.mistral.ai/v1", "", true),
    ("openrouter", "OpenRouter", "openai", "https://openrouter.ai/api/v1", "", true),
];

/// (config key, label, what it is for)
const FUNCS: &[(&str, &str, &str)] = &[
    ("provider", "Panel AI and default", "requests in the panel (<), and every function set to default"),
    ("digest", "Notification digest", "the summary of notifications while you were away"),
    ("chats", "Chat suggestions", "tab in a chat drafts a reply from its recent messages"),
    ("phone", "Questions from the phone", "\"luneo ask …\" in your own WhatsApp chat"),
];

#[derive(Clone, PartialEq, Debug)]
enum Row {
    Provider(String),
    Add,
    Use(usize),
    /// Keep Claude Code started for the next panel question (`ai.warm`).
    Warm,
    /// The start page chat's stored conversations: how many, delete all (B-208 step 3b).
    Chats,
}

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The preset the Add row shows.
    preset: usize,
    /// Remove asked once for this provider: the next Delete does it.
    armed: Option<String>,
    /// "Delete all conversations" asked once: the next Delete does it.
    chats_armed: bool,
    /// Per provider: the last test (when, answer or error, ms).
    tests: HashMap<String, (Instant, Result<(String, u128), String>)>,
    testing: Option<String>,
    /// Per provider: its model list (or why there is none), and whether one is being fetched.
    models: HashMap<String, Result<Vec<String>, String>>,
    fetching: Option<String>,
    /// Per provider that wants a key: stored or not (or why that's unknown).
    keys: HashMap<String, Result<bool, String>>,
    keys_checked: bool,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.armed = None;
        self.keys_checked = false;
        // A failed list may work now (a key was stored, a server started): ask again on the next visit.
        self.models.retain(|_, r| r.is_ok());
    }
}

/// Keyring errors in a few words (the D-Bus texts are long).
fn short(e: &str) -> String {
    if e.contains("not activatable") {
        "no keyring installed (Secret Service)".into()
    } else if e.contains("org.freedesktop.secrets") || e.contains("ServiceUnknown") {
        "no keyring (Secret Service) running".into()
    } else if e.contains("Locked") || e.contains("locked") {
        "the keyring is locked".into()
    } else {
        e.to_string()
    }
}

/// A model name typed in the panel (`m`): set as is, the provider's list can't check it.
pub fn typed_model(app: &mut App, provider: &str, model: String) {
    if set(app, &format!("ai.providers.{provider}.model"), json!(model)) {
        app.ui.setup.ai.tests.remove(provider);
    }
    crate::card::refresh(app);
}

fn providers(app: &App) -> Vec<(String, ProviderCfg)> {
    app.core.config.ai.providers.iter().map(|(k, v)| (k.clone(), v.clone())).collect()
}

fn rows(app: &App) -> Vec<Row> {
    let mut r: Vec<Row> = app.core.config.ai.providers.keys().map(|k| Row::Provider(k.clone())).collect();
    r.push(Row::Add);
    r.extend((0..FUNCS.len()).map(Row::Use));
    r.push(Row::Warm);
    r.push(Row::Chats);
    r
}

/// A row's label and short description, as `paint` draws them (a provider's key state left out).
fn texts(app: &App, r: &Row) -> (String, String) {
    match r {
        Row::Provider(name) => {
            let what = app.core.config.ai.providers.get(name).map(kind_label).unwrap_or_default();
            (name.clone(), what.to_string())
        }
        Row::Add => ("Add a provider".into(), "local models or a cloud API".into()),
        Row::Use(f) => (FUNCS[*f].1.into(), FUNCS[*f].2.into()),
        Row::Warm => ("Keep Claude Code ready".into(), "panel questions with the Claude Code provider".into()),
        Row::Chats => ("Stored conversations".into(), "the start page's chat, the newest 200".into()),
    }
}

/// Setup search (KC 2026-12-11): each row's label and short description as painted, with its
/// index in `rows`.
pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app).iter().enumerate().map(|(row, r)| {
        let (label, what) = texts(app, r);
        crate::setup::SearchRow { row, label, what }
    }).collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.ai;
    p.reset_view();
    p.sel = i.min(n.saturating_sub(1));
}

/// Navigation counts: (functions set to a provider of their own, functions).
pub fn counts(app: &App) -> (usize, usize) {
    let a = &app.core.config.ai;
    let set = [&a.provider, &a.digest, &a.chats, &a.phone].iter().filter(|s| !s.is_empty()).count();
    (set, FUNCS.len())
}

fn run(app: &mut App, name: &str, params: Json) -> bool {
    let call = luneo_proto::Call { name: name.into(), params };
    match crate::actions::run(app, call, false, false, true) {
        Ok(_) => true,
        Err(e) => {
            note(app, &e.message, true);
            false
        }
    }
}

fn set(app: &mut App, key: &str, value: Json) -> bool {
    run(app, "config.set", json!({ "key": key, "value": value }))
}

fn default_name(app: &App) -> String {
    app.core.config.ai.active().map(|(n, _)| n.to_string()).unwrap_or_default()
}

fn func_value<'a>(app: &'a App, key: &str) -> &'a str {
    let a = &app.core.config.ai;
    match key {
        "provider" => &a.provider,
        "digest" => &a.digest,
        "chats" => &a.chats,
        "phone" => &a.phone,
        _ => "",
    }
}

/// Runs `job` on a thread; `done` gets its result on the loop.
pub(crate) fn background<T: Send + 'static>(app: &mut App, job: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(&mut App, T) + 'static) {
    let (tx, rx) = calloop::channel::channel::<T>();
    let mut done = Some(done);
    let ok = app.handle().insert_source(rx, move |ev, _, app: &mut App| {
        if let calloop::channel::Event::Msg(v) = ev
            && let Some(f) = done.take()
        {
            f(app, v);
            crate::card::refresh(app);
        }
    });
    if ok.is_ok() {
        let _ = std::thread::Builder::new().name("luneo-setup-ai".into()).spawn(move || {
            let _ = tx.send(job());
        });
    }
}

/// Looks up which providers have a key (once per page visit; the keyring may ask nothing).
fn check_keys(app: &mut App) {
    if app.ui.setup.ai.keys_checked {
        return;
    }
    app.ui.setup.ai.keys_checked = true;
    let names: Vec<String> = providers(app).into_iter().filter(|(_, p)| p.key && p.kind != "claude-code").map(|(n, _)| n).collect();
    if names.is_empty() {
        return;
    }
    background(
        app,
        move || names.into_iter().map(|n| (n.clone(), crate::ai::secret::lookup(&n).map(|k| k.is_some()))).collect::<Vec<_>>(),
        |app, found| {
            for (n, r) in found {
                app.ui.setup.ai.keys.insert(n, r);
            }
        },
    );
}

/// The provider's model ids (`GET …/models`; Claude Code: its aliases).
fn fetch_models(name: &str, p: &ProviderCfg) -> Result<Vec<String>, String> {
    if p.kind == "claude-code" {
        return Ok(vec!["sonnet".into(), "opus".into(), "haiku".into()]);
    }
    let key = if p.key { crate::ai::secret::lookup(name)? } else { None };
    let base = p.url.trim_end_matches('/');
    let url = if p.kind == "anthropic" { format!("{base}/v1/models?limit=100") } else { format!("{base}/models") };
    let agent: ureq::Agent = ureq::Agent::config_builder().timeout_global(Some(std::time::Duration::from_secs(10))).http_status_as_error(false).build().into();
    let mut r = agent.get(&url);
    if let Some(k) = &key {
        r = if p.kind == "anthropic" { r.header("x-api-key", k).header("anthropic-version", "2023-06-01") } else { r.header("authorization", &format!("Bearer {k}")) };
    }
    let resp = r.call().map_err(|e| format!("{e}"))?;
    let status = resp.status().as_u16();
    let text = resp.into_body().read_to_string().map_err(|e| e.to_string())?;
    if status == 401 || status == 403 {
        return Err(if key.is_none() { "needs an API key (k)".into() } else { "the key was refused".into() });
    }
    if !(200..300).contains(&status) {
        return Err(format!("HTTP {status}"));
    }
    let v: Json = serde_json::from_str(&text).map_err(|_| "no model list in the answer".to_string())?;
    let mut ids: Vec<String> = v["data"]
        .as_array()
        .or(v["models"].as_array())
        .map(|a| a.iter().filter_map(|m| m["id"].as_str().or(m["name"].as_str())).map(|s| s.trim_start_matches("models/").to_string()).collect())
        .unwrap_or_default();
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Err("the provider lists no models".into());
    }
    Ok(ids)
}

/// The model list of a provider if fetched (start page's model switcher, B-208 step 3b).
pub(crate) fn known_models(app: &App, name: &str) -> Option<Result<Vec<String>, String>> {
    app.ui.setup.ai.models.get(name).cloned()
}

/// Fetches a provider's model list unless known or a fetch runs (its end redraws the switcher).
pub(crate) fn fetch_models_for(app: &mut App, name: &str) {
    want_models(app, name);
}

/// Makes `model` of `provider` the default (the start page's model switcher): luneo.toml's
/// `ai.provider` and the provider's model.
pub(crate) fn choose_model(app: &mut App, provider: &str, model: &str) -> Result<(), String> {
    let mut set = |key: String, value: Json| {
        let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": value }) };
        crate::actions::run(app, call, false, false, true).map(|_| ()).map_err(|e| e.message)
    };
    set(format!("ai.providers.{provider}.model"), json!(model))?;
    set("ai.provider".into(), json!(provider))
}

fn want_models(app: &mut App, name: &str) {
    if app.ui.setup.ai.models.contains_key(name) || app.ui.setup.ai.fetching.is_some() {
        return;
    }
    let Some(p) = app.core.config.ai.providers.get(name).cloned() else { return };
    app.ui.setup.ai.fetching = Some(name.to_string());
    let n = name.to_string();
    background(
        app,
        move || fetch_models(&n, &p).map_err(|e| short(&e)),
        {
            let n = name.to_string();
            move |app: &mut App, r: Result<Vec<String>, String>| {
                app.ui.setup.ai.fetching = None;
                // No model chosen yet: the first of the list, changeable with ← →.
                let first = r.as_ref().ok().and_then(|l| l.first().cloned());
                let empty = app.core.config.ai.providers.get(&n).is_some_and(|p| p.model.is_empty());
                app.ui.setup.ai.models.insert(n.clone(), r);
                if empty && let Some(m) = first {
                    set(app, &format!("ai.providers.{n}.model"), json!(m));
                }
                crate::palette::models_arrived(app);
            }
        },
    );
}

/// The next/previous model of the provider's list.
fn step_model(app: &mut App, name: &str, dir: i32) {
    let Some(Ok(list)) = app.ui.setup.ai.models.get(name).cloned() else {
        app.ui.setup.ai.models.remove(name);
        want_models(app, name);
        return;
    };
    let cur = app.core.config.ai.providers.get(name).map(|p| p.model.clone()).unwrap_or_default();
    let i = list.iter().position(|m| *m == cur).map_or(0, |i| (i as i32 + dir).rem_euclid(list.len() as i32) as usize);
    let m = list[i].clone();
    set(app, &format!("ai.providers.{name}.model"), json!(m));
}

fn test(app: &mut App, name: &str) {
    let Some(p) = app.core.config.ai.providers.get(name).cloned() else { return };
    if p.model.is_empty() && p.kind != "claude-code" {
        app.ui.setup.ai.tests.insert(name.into(), (Instant::now(), Err("pick a model first (← →)".into())));
        return;
    }
    app.ui.setup.ai.testing = Some(name.to_string());
    let started = Instant::now();
    let n = name.to_string();
    let r = crate::ai::oneshot::ask_with(
        app,
        name.to_string(),
        p,
        "You are a connection test. Answer with one short sentence.".into(),
        "Say hello and name the model you are.".into(),
        move |app, r| {
            let a = &mut app.ui.setup.ai;
            if a.testing.as_deref() == Some(&n) {
                a.testing = None;
            }
            let r = r.map(|t| (crate::ai::oneshot::plain(&t).trim().replace('\n', " "), started.elapsed().as_millis()));
            a.tests.insert(n, (Instant::now(), r));
            crate::card::refresh(app);
        },
    );
    if let Err(e) = r {
        app.ui.setup.ai.testing = None;
        app.ui.setup.ai.tests.insert(name.into(), (Instant::now(), Err(e)));
    }
}

/// Adds the preset the Add row shows (a free name, its model list fetched for picking).
fn add(app: &mut App) {
    let (base, _, kind, url, model, key) = PRESETS[app.ui.setup.ai.preset % PRESETS.len()];
    let mut name = base.to_string();
    let mut k = 2;
    while app.core.config.ai.providers.contains_key(&name) {
        name = format!("{base}-{k}");
        k += 1;
    }
    let mut v = json!({ "type": kind, "model": model, "key": key });
    if !url.is_empty() {
        v["url"] = json!(url);
    }
    if set(app, &format!("ai.providers.{name}"), v) {
        note(app, &format!("{name} added{}", if key { ": k sets its API key" } else { "" }), false);
        app.ui.setup.ai.keys_checked = false;
        let list = rows(app);
        if let Some(i) = list.iter().position(|r| *r == Row::Provider(name.clone())) {
            app.ui.setup.ai.sel = i;
        }
        if !key {
            want_models(app, &name);
        }
    }
}

fn remove(app: &mut App, name: &str) {
    if !run(app, "config.unset", json!({ "key": format!("ai.providers.{name}") })) {
        return;
    }
    // Functions that named it fall back to the default.
    for (key, ..) in FUNCS {
        if func_value(app, key) == name {
            run(app, "config.unset", json!({ "key": format!("ai.{key}") }));
        }
    }
    let a = &mut app.ui.setup.ai;
    a.tests.remove(name);
    a.models.remove(name);
    a.keys.remove(name);
    note(app, &format!("{name} removed (its key stays in the keyring)"), false);
}

/// A function's provider one step on: default → each provider → default.
fn step_func(app: &mut App, f: usize, dir: i32) {
    let key = FUNCS[f].0;
    let mut choices: Vec<String> = if key == "provider" { Vec::new() } else { vec![String::new()] };
    choices.extend(app.core.config.ai.providers.keys().cloned());
    if choices.is_empty() {
        return;
    }
    let cur = if key == "provider" { default_name(app) } else { func_value(app, key).to_string() };
    let i = choices.iter().position(|c| *c == cur).map_or(0, |i| (i as i32 + dir).rem_euclid(choices.len() as i32) as usize);
    let v = choices[i].clone();
    if v.is_empty() {
        run(app, "config.unset", json!({ "key": format!("ai.{key}") }));
    } else {
        set(app, &format!("ai.{key}"), json!(v));
    }
}

fn act(app: &mut App, r: &Row, k: Keysym) {
    if !matches!(k, Keysym::Delete) {
        app.ui.setup.ai.armed = None;
        app.ui.setup.ai.chats_armed = false;
    }
    match (r, k) {
        (Row::Provider(n), Keysym::Return | Keysym::KP_Enter) => test(app, n),
        (Row::Provider(n), Keysym::Left | Keysym::Right) => step_model(app, n, if k == Keysym::Right { 1 } else { -1 }),
        (Row::Provider(n), Keysym::m) => {
            let cur = app.core.config.ai.providers.get(n).map(|p| p.model.clone()).unwrap_or_default();
            crate::palette::ask_model(app, n, &cur);
        }
        (Row::Provider(n), Keysym::space | Keysym::d) => {
            set(app, "ai.provider", json!(n));
        }
        (Row::Provider(n), Keysym::k) => {
            if app.core.config.ai.providers.get(n).is_some_and(|p| p.kind == "claude-code") {
                note(app, "Claude Code uses your own login, no key", false);
            } else {
                // A provider added without a key (a local server behind a proxy …) now wants one.
                if app.core.config.ai.providers.get(n).is_some_and(|p| !p.key) {
                    set(app, &format!("ai.providers.{n}.key"), json!(true));
                }
                crate::palette::ask_secret_key(app, n);
                app.ui.setup.ai.keys_checked = false;
            }
        }
        (Row::Provider(n), Keysym::Delete) if app.ui.setup.ai.armed.as_deref() != Some(n) => app.ui.setup.ai.armed = Some(n.clone()),
        (Row::Provider(n), Keysym::Delete) => {
            app.ui.setup.ai.armed = None;
            remove(app, &n.clone());
        }
        (Row::Add, Keysym::Left | Keysym::Right) => {
            let p = &mut app.ui.setup.ai;
            let n = PRESETS.len() as i32;
            p.preset = (p.preset as i32 + if k == Keysym::Right { 1 } else { -1 }).rem_euclid(n) as usize;
        }
        (Row::Add, Keysym::Return | Keysym::KP_Enter | Keysym::space) => add(app),
        (Row::Use(f), Keysym::Left | Keysym::Right | Keysym::Return | Keysym::KP_Enter | Keysym::space) => {
            step_func(app, *f, if k == Keysym::Left { -1 } else { 1 })
        }
        (Row::Warm, Keysym::Left | Keysym::Right | Keysym::Return | Keysym::KP_Enter | Keysym::space) => {
            let on = !app.core.config.ai.warm;
            set(app, "ai.warm", json!(on));
        }
        (Row::Chats, Keysym::Delete) if !app.ui.setup.ai.chats_armed => app.ui.setup.ai.chats_armed = true,
        (Row::Chats, Keysym::Delete) => {
            app.ui.setup.ai.chats_armed = false;
            let list = crate::ai::chatlog::list();
            let n = list.len();
            for c in list {
                crate::ai::delete_chat(app, &c.id);
            }
            note(app, &format!("{n} conversation{} deleted", if n == 1 { "" } else { "s" }), false);
        }
        _ => {}
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    check_keys(app);
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.ai.sel.min(n - 1);
    match k.sym {
        Keysym::Down | Keysym::Up => {
            let p = &mut app.ui.setup.ai;
            p.armed = None;
            p.chats_armed = false;
            p.sel = if k.sym == Keysym::Down { (sel + 1).min(n - 1) } else { sel.saturating_sub(1) };
            if let Some(Row::Provider(name)) = list.get(app.ui.setup.ai.sel) {
                want_models(app, &name.clone());
            }
        }
        Keysym::Escape if app.ui.setup.ai.armed.is_some() => app.ui.setup.ai.armed = None,
        Keysym::Escape if app.ui.setup.ai.chats_armed => app.ui.setup.ai.chats_armed = false,
        Keysym::Return | Keysym::KP_Enter | Keysym::space | Keysym::Left | Keysym::Right | Keysym::Delete | Keysym::d | Keysym::k | Keysym::m => {
            act(app, &list[sel], k.sym)
        }
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    check_keys(app);
    match *hit {
        Hit::SetupRow(r) => {
            app.ui.setup.ai.sel = r;
            app.ui.setup.ai.armed = None;
            if let Some(Row::Provider(name)) = rows(app).get(r) {
                want_models(app, &name.clone());
            }
        }
        // ‹ › of a row: field = row * 4 + (0 left, 1 right, 2 the row's button).
        Hit::SetupField(f) => {
            let (r, part) = (f / 4, f % 4);
            app.ui.setup.ai.sel = r;
            if let Some(row) = rows(app).get(r).cloned() {
                let k = match part {
                    0 => Keysym::Left,
                    1 => Keysym::Right,
                    _ => Keysym::Return,
                };
                act(app, &row, k);
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.ai;
    p.armed = None;
    p.chats_armed = false;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match rows(app).get(app.ui.setup.ai.sel) {
        Some(Row::Provider(n)) if app.ui.setup.ai.armed.as_deref() == Some(n) => "delete again: remove it · esc cancel",
        Some(Row::Provider(_)) => "enter test · ← → model · m type a model · space default · k API key · del remove",
        Some(Row::Add) => "← → choose · enter add · tab sections",
        Some(Row::Use(_)) => "← → provider · tab sections",
        Some(Row::Warm) => "enter switches · tab sections",
        Some(Row::Chats) if app.ui.setup.ai.chats_armed => "delete again: delete them all · esc cancel",
        Some(Row::Chats) => "del deletes them all · ctrl+h on the start page lists them · tab sections",
        None => "tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.ai;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "preset": PRESETS[p.preset % PRESETS.len()].0,
        "armed": p.armed,
        "testing": p.testing,
        "fetching": p.fetching,
        "tests": p.tests.iter().map(|(k, (_, r))| (k.clone(), match r {
            Ok((_, ms)) => json!({ "ok": true, "ms": ms }),
            Err(e) => json!({ "ok": false, "error": e }),
        })).collect::<serde_json::Map<_, _>>(),
        "models": p.models.iter().map(|(k, r)| (k.clone(), match r {
            Ok(l) => json!(l.len()),
            Err(e) => json!(e),
        })).collect::<serde_json::Map<_, _>>(),
        "keys": p.keys.iter().map(|(k, r)| (k.clone(), match r {
            Ok(b) => json!(b),
            Err(e) => json!(e),
        })).collect::<serde_json::Map<_, _>>(),
    })
}

pub fn snapshot_state(app: &mut App) {
    let p = &mut app.ui.setup.ai;
    p.sel = 0;
    p.armed = None;
}

// ---------------------------------------------------------------------------------------------
// Paint

fn kind_label(p: &ProviderCfg) -> &'static str {
    match p.kind.as_str() {
        "claude-code" => "Claude Code",
        "anthropic" => "Anthropic API",
        _ if p.url.starts_with("http://127.") || p.url.starts_with("http://localhost") => "local server",
        _ => "OpenAI-compatible",
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.ai;
    let list = rows(app);
    let sel = p.sel.min(list.len() - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let vx = crate::setup::value_x(lx, lw);
    let row_h = ROW_H + 24.0;
    let def = default_name(app);
    let mut ry = y + 6.0;
    let section = |c: &mut Canvas, ry: &mut f32, s: &str| {
        c.text(lx + 20.0, *ry + SUB_H - 9.0, &upper(t, s), lf, t.faint);
        *ry += SUB_H;
    };
    let room = y + h - DETAIL_H;
    for (i, r) in list.iter().enumerate() {
        match r {
            Row::Provider(_) if i == 0 => section(c, &mut ry, "Providers"),
            Row::Add if i == 0 => section(c, &mut ry, "Providers · none yet"),
            Row::Use(0) => {
                ry += 8.0;
                section(c, &mut ry, "Use for")
            }
            _ => {}
        }
        if ry + row_h > room {
            break;
        }
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(i));
        let label_f = ui(t, t.fs_body, is_sel);
        let what = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, vx - lx - 50.0);
            c.text(lx + 36.0, dy, &s, sf, t.faint);
        };
        let meaning = |c: &mut Canvas, s: &str, col| {
            let s = fit(c, s, sf, lx + lw - vx - 20.0);
            c.text(vx, dy, &s, sf, col);
        };
        // ‹ value › with hits for both arrows.
        let chooser = |c: &mut Canvas, hits: &mut Hits, s: &str, col| {
            let s = fit(c, s, bf, lx + lw - vx - 80.0);
            let aw = c.measure("‹ ", bf);
            c.text(vx, ly, "‹", bf, t.faint);
            let w = c.text(vx + aw, ly, &s, ui(t, t.fs_body, is_sel), col);
            c.text(vx + aw + w + 6.0, ly, "›", bf, t.faint);
            hits.push(vx - 6.0, ly - 12.0, aw + 6.0, 24.0, Hit::SetupField(i * 4));
            hits.push(vx + aw + w, ly - 12.0, 24.0, 24.0, Hit::SetupField(i * 4 + 1));
        };
        match r {
            Row::Provider(name) => {
                let Some(pc) = app.core.config.ai.providers.get(name) else { continue };
                let star = if *name == def { "  ★ default" } else { "" };
                let w = c.text(lx + 36.0, ly, name, label_f, t.text);
                if !star.is_empty() {
                    c.text(lx + 36.0 + w, ly, star, sf, t.accent);
                }
                let key = if pc.kind == "claude-code" || !pc.key {
                    String::new()
                } else {
                    match p.keys.get(name) {
                        Some(Ok(true)) => " · key stored".into(),
                        Some(Ok(false)) => " · no key yet (k)".into(),
                        Some(Err(e)) => format!(" · {}", short(e)),
                        None => String::new(),
                    }
                };
                what(c, &format!("{}{key}", kind_label(pc)));
                let model = if pc.model.is_empty() { "pick a model".to_string() } else { pc.model.clone() };
                chooser(c, hits, &model, if pc.model.is_empty() { t.warn } else { t.text });
                let (m, col) = if p.armed.as_deref() == Some(name.as_str()) {
                    ("delete again removes it (the key stays in the keyring)".to_string(), t.warn)
                } else if p.testing.as_deref() == Some(name.as_str()) {
                    ("testing …".to_string(), t.accent)
                } else if p.fetching.as_deref() == Some(name.as_str()) {
                    ("loading the model list …".to_string(), t.faint)
                } else if let Some((_, r)) = p.tests.get(name) {
                    match r {
                        Ok((a, ms)) if *ms < 1000 => (format!("ok in {ms} ms: {a}"), t.ok),
                        Ok((a, ms)) => (format!("ok in {:.1} s: {a}", *ms as f32 / 1000.0), t.ok),
                        Err(e) => (e.clone(), t.warn),
                    }
                } else if let Some(Err(e)) = p.models.get(name) {
                    (format!("no model list: {e} · m types a name"), t.warn)
                } else if let Some(Ok(l)) = p.models.get(name) {
                    (format!("{} models · enter tests it", l.len()), t.faint)
                } else {
                    ("enter tests it".to_string(), t.faint)
                };
                meaning(c, &m, col);
            }
            Row::Add => {
                c.text(lx + 36.0, ly, "Add a provider", label_f, t.text);
                what(c, "local models or a cloud API");
                let (_, label, _, url, _, key) = PRESETS[p.preset % PRESETS.len()];
                chooser(c, hits, label, t.text);
                let m = if key {
                    "needs an API key from the provider (k after adding)".to_string()
                } else if url.is_empty() {
                    "runs the claude CLI you are signed in to".to_string()
                } else {
                    format!("no key · {url}")
                };
                meaning(c, &m, t.faint);
            }
            Row::Use(f) => {
                let (key, label, about) = FUNCS[*f];
                c.text(lx + 36.0, ly, label, label_f, t.text);
                what(c, about);
                let v = func_value(app, key);
                let shown = if key == "provider" {
                    if def.is_empty() { "no provider yet".to_string() } else { def.clone() }
                } else if v.is_empty() || !app.core.config.ai.providers.contains_key(v) {
                    format!("default ({})", if def.is_empty() { "none" } else { &def })
                } else {
                    v.to_string()
                };
                chooser(c, hits, &shown, t.text);
                let local = app.core.config.ai.for_fn(key).is_some_and(|(_, p)| {
                    p.kind == "claude-code" || p.url.starts_with("http://127.") || p.url.starts_with("http://localhost")
                });
                let m = match app.core.config.ai.for_fn(key) {
                    None => "nothing is asked until a provider exists",
                    Some((_, p)) if p.kind == "claude-code" => "Claude Code on this computer, your subscription",
                    Some(_) if local => "stays on this computer",
                    Some(_) => "the text goes to this provider",
                };
                meaning(c, m, t.faint);
            }
            Row::Chats => {
                c.text(lx + 36.0, ly, "Stored conversations", label_f, t.text);
                what(c, "the start page's chat, the newest 200");
                let n = crate::ai::chatlog::list().len();
                c.text(vx, ly, &format!("{n} stored"), ui(t, t.fs_body, is_sel), t.text);
                let (m, col) = if p.chats_armed {
                    ("delete again deletes all of them", t.warn)
                } else {
                    ("on this computer only · del deletes them all", t.faint)
                };
                meaning(c, m, col);
            }
            Row::Warm => {
                c.text(lx + 36.0, ly, "Keep Claude Code ready", label_f, t.text);
                what(c, "panel questions with the Claude Code provider");
                let on = app.core.config.ai.warm;
                chooser(c, hits, if on { "on" } else { "off" }, t.text);
                let m = if on {
                    "answers start sooner · one waiting process (~70 MB)"
                } else {
                    "starts when you ask · nothing runs in between"
                };
                meaning(c, m, t.faint);
            }
        }
        ry += row_h;
    }
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = fit(c, "luneo asks only when you do: the panel, a digest, a suggestion or a question from your phone.", bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, "API keys stay in your keyring (Secret Service) · [ai.providers] in luneo.toml has the same settings", sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}
