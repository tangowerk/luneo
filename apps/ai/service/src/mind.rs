//! A request from the question to the answer: the message for the model, its rounds, the calls luneod runs for it, the
//! conversation on disk.

use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use serde::Deserialize;
use serde_json::{Value as Json, json};

use crate::llm::{Api, Msg, Req, Tool, ToolCall, ToolResult};
use crate::worker::{Event, Job, Worker};
use crate::{Ev, chatlog, claude, emit, once, prompt};

/// The model's way to say that no tool fits; the only one that isn't luneod's.
const CANNOT: &str = "cannot_do";
/// The state goes to luneod at most this often.
const STATE_EVERY: Duration = Duration::from_millis(40);
/// How often an answer that is still coming goes to the disk.
const SAVE_EVERY: Duration = Duration::from_secs(1);

/// `[ai]` of luneo.toml (what of it matters here).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct Cfg {
    pub provider: String,
    pub mode: String,
    pub max_rounds: u8,
    pub max_tokens: u32,
    pub warm: bool,
    pub providers: BTreeMap<String, Provider>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Provider {
    #[serde(rename = "type")]
    pub kind: String,
    pub url: String,
    pub model: String,
    /// It needs a key from the Secret Service.
    pub key: bool,
    pub effort: Option<String>,
    pub temperature: Option<f32>,
    pub command: Option<String>,
    pub vision: Option<bool>,
}

impl Cfg {
    pub fn active(&self) -> Option<(&str, &Provider)> {
        let found = if self.provider.is_empty() { self.providers.iter().next() } else { self.providers.get_key_value(&self.provider) };
        found.map(|(k, v)| (k.as_str(), v))
    }

    /// The active provider takes images.
    fn vision(&self) -> bool {
        self.active().is_some_and(|(_, p)| p.vision.unwrap_or(p.kind != "openai"))
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub effect: String,
    pub ok: bool,
    /// A change outside luneo's journal (Claude Code's shell and file tools): undo can't revert it.
    pub irreversible: bool,
    /// What the tool returned (Claude Code's own tools), shown folded under the step.
    pub output: Option<String>,
}

/// One question and what came of it.
#[derive(Clone, Debug, Default)]
pub struct Turn {
    pub ask: String,
    pub answer: String,
    pub steps: Vec<Step>,
    pub error: Option<String>,
    pub done: bool,
    pub started: Option<Instant>,
    /// Time to the first text or tool call, and to the end.
    pub first: Option<Duration>,
    pub took: Option<Duration>,
    /// Who answered: "provider · model".
    pub by: String,
    /// luneod's number of the request (none: from the disk).
    pub req: Option<u64>,
}

impl Turn {
    /// Records the first output of the reply.
    pub fn first_output(&mut self) {
        if self.first.is_none() {
            self.first = self.started.map(|s| s.elapsed());
        }
    }

    fn json(&self) -> Json {
        let ms = |d: Option<Duration>| d.map(|d| d.as_millis() as u64);
        let step = |s: &Step| json!({ "effect": s.effect, "ok": s.ok, "irreversible": s.irreversible, "output": s.output });
        json!({ "ask": self.ask, "answer": self.answer, "steps": self.steps.iter().map(step).collect::<Vec<_>>(), "error": self.error,
            "done": self.done, "by": self.by, "req": self.req, "first_ms": ms(self.first), "ms": ms(self.took) })
    }
}

/// Tool calls of one reply on their way through luneod.
struct Calls {
    calls: Vec<ToolCall>,
    next: usize,
    results: Vec<ToolResult>,
    /// The model wants to go on after them (it read something, or one failed).
    more: bool,
    /// The number luneod answers with.
    waits: u64,
}

pub struct Session {
    pub id: u64,
    pub provider: String,
    pub model: String,
    messages: Vec<Msg>,
    pub turns: Vec<Turn>,
    /// The running model call.
    pub busy: Option<u64>,
    calls: Option<Calls>,
    pub round: u8,
    pub dry_run: bool,
    /// From the CLI: not stored, nobody to confirm anything.
    pub headless: bool,
    /// Claude Code's session id (follow-ups resume it).
    pub claude: Option<String>,
    /// The stored conversation; None: headless.
    pub chat: Option<String>,
    /// Earlier questions and answers for the next message (the provider changed mid-conversation).
    carry: Option<String>,
}

impl Session {
    pub fn turn(&mut self) -> Option<&mut Turn> {
        self.turns.last_mut()
    }

    fn working(&self) -> bool {
        self.busy.is_some() || self.calls.is_some()
    }
}

pub struct Mind {
    pub tx: Sender<Ev>,
    pub cfg: Cfg,
    pub settings: String,
    pub wm: String,
    /// `luneo`, for Claude Code's MCP server.
    pub luneo: String,
    tools: Vec<Tool>,
    image_tools: Vec<Tool>,
    pub session: Option<Session>,
    /// What `luneo ask` talked about last, while the window's conversation is the current one.
    asked: Option<Session>,
    /// `luneo ask` took the place of the window's conversation.
    left_chat: bool,
    saved_at: Instant,
    worker: Option<Worker>,
    /// The conversation's `claude -p`, and a warm one for the next conversation.
    pub claude: Option<claude::Run>,
    pub spare: Option<claude::Spare>,
    pub spare_failures: u8,
    pub spare_at: Option<Instant>,
    seq: u64,
    /// The state changed; told so far: session, and how many of its turns are final there.
    dirty: bool,
    told_at: Instant,
    told: (Option<u64>, usize),
}

/// A session id: Claude Code's MCP server carries it, so it must not be guessable.
pub fn new_id() -> u64 {
    let mut b = [0u8; 8];
    // SAFETY: getrandom into a local buffer.
    unsafe { libc::getrandom(b.as_mut_ptr() as *mut libc::c_void, b.len(), 0) };
    (u64::from_ne_bytes(b) >> 11).max(1) // stays exact as a JSON number (53 bits)
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// "spark · qwen4-35b" (the provider alone when it names no model).
fn answered_by(provider: &str, model: &str) -> String {
    if model.is_empty() { provider.to_string() } else { format!("{provider} · {model}") }
}

fn tools(v: &Json) -> Vec<Tool> {
    let t = |t: &Json| Some(Tool { name: t["name"].as_str()?.into(), description: t["description"].as_str().unwrap_or("").into(), schema: t["schema"].clone() });
    v.as_array().into_iter().flatten().filter_map(t).collect()
}

fn reply(req: &Json, r: Result<Json, String>) -> Json {
    match r {
        Ok(data) => json!({ "event": "reply", "req": req, "ok": true, "data": data }),
        Err(e) => json!({ "event": "reply", "req": req, "ok": false, "error": e }),
    }
}

impl Mind {
    pub fn new(tx: Sender<Ev>) -> Mind {
        Mind {
            tx, cfg: Cfg::default(), settings: String::new(), wm: String::new(), luneo: "luneo".into(), tools: Vec::new(), image_tools: Vec::new(),
            session: None, asked: None, left_chat: false, saved_at: Instant::now(), worker: None, claude: None, spare: None, spare_failures: 0, spare_at: None, seq: 0, dirty: false, told_at: Instant::now(), told: (None, 0),
        }
    }

    pub fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// A line from luneod.
    pub fn line(&mut self, v: Json) {
        let text = |k: &str| v[k].as_str().unwrap_or("");
        match text("cmd") {
            "config" => self.config(&v),
            "ask" => {
                let r = self.ask(&v);
                self.tell();
                emit(&reply(&v["req"], r.map(|id| json!({ "session": id }))));
            }
            "result" => self.result(&v),
            "step" => {
                if self.session.as_ref().is_some_and(|s| v["session"] == s.id) {
                    self.push_step(text("effect").into(), v["ok"] == true, v["irreversible"] == true);
                    self.changed();
                }
            }
            "cancel" => self.cancel(v["why"].as_str().unwrap_or("cancelled")),
            "restore" => self.restore(),
            "new_chat" => self.new_chat(),
            "open_chat" => {
                let r = self.open_chat(text("id"));
                emit(&reply(&v["req"], r.map(|_| Json::Null)));
            }
            "delete_chat" => {
                let id = text("id");
                if self.session.as_ref().is_some_and(|s| s.chat.as_deref() == Some(id)) {
                    self.new_chat();
                }
                chatlog::delete(id);
                self.changed();
            }
            "delete_all" => {
                self.new_chat();
                let all = chatlog::list();
                all.iter().for_each(|c| chatlog::delete(&c.id));
                emit(&reply(&v["req"], Ok(json!(all.len()))));
            }
            "history" => {
                let one = |c: &chatlog::Chat| {
                    let title = c.turns.first().map_or("", |t| t.ask.lines().next().unwrap_or(""));
                    json!({ "id": c.id, "title": title, "updated": c.updated, "by": answered_by(&c.provider, &c.model), "turns": c.turns.len() })
                };
                emit(&reply(&v["req"], Ok(chatlog::list().iter().map(one).collect())));
            }
            "count" => emit(&reply(&v["req"], Ok(json!(chatlog::list().len())))),
            "once" => self.once(&v),
            // Which providers have a key; never the keys.
            "keys" => {
                let names: Vec<String> = v["providers"].as_array().into_iter().flatten().filter_map(|n| n.as_str().map(String::from)).collect();
                self.aside(&v["req"], move || {
                    let one = |n: &String| match crate::secret::lookup(n) {
                        Ok(k) => (n.clone(), json!({ "has": k.is_some() })),
                        Err(e) => (n.clone(), json!({ "error": e })),
                    };
                    Ok(Json::Object(names.iter().map(one).collect()))
                });
            }
            "models" => {
                let name = text("provider").to_string();
                match self.cfg.providers.get(&name).cloned() {
                    Some(p) => self.aside(&v["req"], move || crate::models::list(&name, &p).map(|l| json!(l))),
                    None => emit(&reply(&v["req"], Err(format!("no provider {name}")))),
                }
            }
            "store_key" => {
                let (req, provider, key) = (v["req"].as_u64().unwrap_or(0), text("provider").to_string(), text("key").to_string());
                if let Err(e) = self.work(Job::StoreKey { req, provider, key }) {
                    emit(&reply(&v["req"], Err(e)));
                }
            }
            c => eprintln!("luneo-mind: unknown line {c:?}"),
        }
    }

    fn config(&mut self, v: &Json) {
        match serde_json::from_value(v["ai"].clone()) {
            Ok(c) => self.cfg = c,
            Err(e) => return eprintln!("luneo-mind: config: {e}"),
        }
        self.settings = v["settings"].as_str().unwrap_or("").into();
        self.wm = v["wm"].as_str().unwrap_or("").into();
        self.luneo = v["luneo"].as_str().unwrap_or("luneo").into();
        self.tools = tools(&v["tools"]);
        self.image_tools = tools(&v["image_tools"]);
        self.spare_failures = 0;
        self.ensure_spare();
    }

    fn work(&mut self, j: Job) -> Result<(), String> {
        if self.worker.is_none() {
            self.worker = Some(Worker::start(self.tx.clone())?);
        }
        self.worker.as_ref().expect("started").send(j)
    }

    /// Work of its own thread, answered as `req`.
    fn aside(&self, req: &Json, f: impl FnOnce() -> Result<Json, String> + Send + 'static) {
        let (tx, req) = (self.tx.clone(), req.clone());
        std::thread::spawn(move || {
            let r = f();
            let _ = tx.send(Ev::Reply(reply(&req, r)));
        });
    }

    fn once(&mut self, v: &Json) {
        let req = &v["req"];
        let name = v["provider"].as_str().unwrap_or("").to_string();
        let Some(p) = self.cfg.providers.get(&name).cloned() else {
            return emit(&reply(req, Err("no AI provider configured".into())));
        };
        if p.model.is_empty() {
            return emit(&reply(req, Err(format!("no model chosen for {name}: Setup → AI"))));
        }
        let (system, prompt) = (v["system"].as_str().unwrap_or("").to_string(), v["prompt"].as_str().unwrap_or("").to_string());
        let max = self.cfg.max_tokens;
        self.aside(req, move || once::ask(&name, &p, max, &system, &prompt).map(|s| json!(s)));
    }

    // Requests

    fn ask(&mut self, v: &Json) -> Result<u64, String> {
        let text = v["text"].as_str().unwrap_or("").trim();
        if text.is_empty() {
            return Err("nothing to ask".into());
        }
        let (dry_run, headless, new) = (v["dry_run"] == true, v["headless"] == true, v["new"] == true);
        let (name, p) = self.cfg.active().map(|(n, p)| (n.to_string(), p.clone())).ok_or("no AI provider configured")?;
        let is_claude = p.kind == claude::KIND;
        if !is_claude {
            Api::parse(&p.kind).ok_or("unknown provider type")?;
        }
        if p.model.is_empty() {
            return Err(format!("no model chosen for {name}: Setup → AI"));
        }
        if headless && self.session.as_ref().is_some_and(|s| s.chat.is_some() && s.working()) {
            return Err("busy: the AI conversation is running".into());
        }
        self.cancel("the user asked something else instead");
        self.left_chat = headless && self.session.as_ref().is_some_and(|s| s.chat.is_some());
        if headless && !new && self.asked.is_some() {
            self.claude_kill();
            self.session = self.asked.take();
            self.told = (None, 0);
        }
        if !headless && !new {
            self.restore();
        }
        let keep = !new
            && self.session.as_ref().is_some_and(|s| s.headless == headless && s.dry_run == dry_run && (headless || s.chat.is_some()));
        if keep {
            // The conversation goes on with the model chosen now (B-208 step 3, Q3/Q7): the same provider resumes
            // its session, another one gets the conversation as text.
            let s = self.session.as_mut().expect("kept");
            if s.provider != name || s.model != p.model {
                if s.provider != name {
                    s.carry = carry_text(&s.turns);
                    s.messages.clear();
                    s.claude = None;
                    s.provider = name.clone();
                }
                s.model = p.model.clone();
                // A running Claude Code process has the old model.
                self.claude_kill();
            }
        } else {
            // A new conversation: the old one's Claude Code process goes; the warm one takes over.
            self.claude_kill();
            let id = is_claude.then(|| self.spare_id(&name, dry_run)).flatten().unwrap_or_else(new_id);
            let chat = (!headless).then(chatlog::new_id);
            if chat.is_some() {
                chatlog::set_current(chat.as_deref());
            }
            self.session = Some(Session {
                id, provider: name, model: p.model.clone(), messages: Vec::new(), turns: Vec::new(), busy: None, calls: None, round: 0, dry_run,
                headless, claude: None, chat, carry: None,
            });
            self.told = (None, 0);
        }
        let s = self.session.as_mut().expect("just set");
        let by = answered_by(&s.provider, &s.model);
        let snap = v["snapshot"].as_str().unwrap_or("");
        // The model doesn't know itself: it read "Opus 5.5" off a Claude Code window once (B-208).
        let mut msg = format!(
            "You answer as luneo's AI provider {by}. Models named on screen (agent windows, terminals) are other \
             programs, not you.\nDesktop state:\n{snap}\nRequest: {text}"
        );
        let (context, image) = (&v["context"], &v["image"]);
        if let Some(c) = context["text"].as_str().filter(|c| !c.is_empty()) {
            msg.push_str(&format!("\n\n{c}"));
        }
        if let Some(c) = s.carry.take() {
            msg = format!("The conversation so far (another model answered it):\n{c}\n\n{msg}");
        }
        let tags: Vec<&str> = context["tags"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();
        let ask = match (tags.is_empty(), image.is_null()) {
            (false, _) => format!("[{}] {text}", tags.join(" · ")),
            (_, false) => format!("[screenshot] {text}"),
            _ => text.to_string(),
        };
        s.turns.push(Turn { ask, started: Some(Instant::now()), by, req: v["req"].as_u64(), ..Turn::default() });
        s.round = 0;
        let id = s.id;
        let size = format!("{}x{} px", image["w"], image["h"]);
        let png = match (image["ocr"].as_str(), image["png"].as_str()) {
            (Some(ocr), _) => {
                msg.push_str(&format!("\n\nThe user attached a screenshot ({size}) of their screen. You can't see images; its text (OCR) is:\n{ocr}"));
                None
            }
            (None, Some(png)) => {
                msg.push_str(&format!("\n\nThe user attached the screenshot below ({size}) of part of their screen."));
                Some(png.to_string())
            }
            _ => None,
        };
        self.save();
        if is_claude {
            let content = match png {
                Some(data) => json!([
                    { "type": "image", "source": { "type": "base64", "media_type": "image/jpeg", "data": data } },
                    { "type": "text", "text": msg },
                ]),
                None => json!(msg),
            };
            if let Err(e) = self.claude_start(content) {
                self.finish(Some(e));
            }
            self.changed();
        } else {
            let m = match png {
                Some(png) => Msg::UserImage { text: msg, png },
                None => Msg::User(msg),
            };
            self.session.as_mut().expect("just set").messages.push(m);
            self.round();
        }
        Ok(id)
    }

    /// Sends the conversation for the next model round.
    fn round(&mut self) {
        if let Err(e) = self.send_round() {
            self.finish(Some(e));
        }
        self.changed();
    }

    fn send_round(&mut self) -> Result<(), String> {
        let vision = self.cfg.vision();
        let s = self.session.as_ref().ok_or("no session")?;
        let p = self.cfg.providers.get(&s.provider).ok_or("provider gone")?;
        let mut system = prompt::own(&self.wm, &self.settings);
        let mut tools = self.tools.clone();
        if vision {
            system.push_str(&format!("\n\n{}", prompt::VISION_NOTE));
            tools.extend(self.image_tools.iter().cloned());
        }
        let req = Req {
            api: Api::parse(&p.kind).ok_or("unknown provider type")?,
            url: p.url.clone(),
            model: p.model.clone(),
            key: None,
            effort: p.effort.clone(),
            temperature: p.temperature,
            max_tokens: self.cfg.max_tokens,
            system,
            tools,
            messages: s.messages.clone(),
        };
        let (provider, want_key) = (s.provider.clone(), p.key);
        let seq = self.next_seq();
        if self.worker.is_none() {
            self.worker = Some(Worker::start(self.tx.clone())?);
        }
        let w = self.worker.as_ref().expect("started");
        w.current.store(seq, std::sync::atomic::Ordering::Relaxed);
        w.send(Job::Chat { seq, provider, want_key, req: Box::new(req) })?;
        let s = self.session.as_mut().expect("checked");
        s.busy = Some(seq);
        s.round += 1;
        // A later round's text replaces the earlier one (that was a preamble to the calls).
        if s.round > 1
            && let Some(t) = s.turn()
        {
            t.answer.clear();
        }
        Ok(())
    }

    pub fn worker(&mut self, e: Event) {
        match e {
            Event::KeyStored { req, result } => emit(&reply(&json!(req), result.map(|_| Json::Null))),
            Event::Delta { seq, text } => {
                let Some(s) = self.session.as_mut().filter(|s| s.busy == Some(seq)) else { return };
                if let Some(t) = s.turn() {
                    t.first_output();
                    t.answer.push_str(&text);
                }
                // A crash loses no more than the last moment of the answer.
                if self.saved_at.elapsed() >= SAVE_EVERY {
                    self.saved_at = Instant::now();
                    self.save();
                }
                self.changed();
            }
            Event::Done { seq, result } => {
                let Some(s) = self.session.as_mut().filter(|s| s.busy == Some(seq)) else { return };
                s.busy = None;
                if let Some(t) = s.turn() {
                    t.first_output();
                }
                let mut turn = match result {
                    Ok(t) => t,
                    Err(e) => return self.finish(Some(e)),
                };
                if matches!(turn.stop.as_deref(), Some("max_tokens" | "length"))
                    && let Some(t) = s.turn()
                {
                    t.error = Some("the reply was cut off (ai.max_tokens)".into());
                }
                if turn.calls.is_empty()
                    && turn.raw.is_none()
                    && let Some(c) = text_call(&turn.text, self.tools.iter().chain(&self.image_tools))
                {
                    // Some local models write the call as text: treat it as the call.
                    if let Some(t) = s.turn() {
                        t.answer.clear();
                    }
                    turn.text.clear();
                    turn.calls.push(c);
                }
                let calls = turn.calls.clone();
                s.messages.push(Msg::Assistant { text: turn.text, calls: turn.calls, raw: turn.raw });
                if calls.is_empty() {
                    return self.finish(None);
                }
                s.calls = Some(Calls { calls, next: 0, results: Vec::new(), more: false, waits: 0 });
                self.run_calls();
                self.changed();
            }
        }
    }

    /// Hands the next tool call to luneod, or ends the round when there is none left.
    fn run_calls(&mut self) {
        let n = self.next_seq();
        // luneod knows the turn before it runs something for it.
        self.tell();
        loop {
            let Some(s) = self.session.as_mut() else { return };
            let Some(c) = s.calls.as_mut() else { return };
            let Some(tc) = c.calls.get(c.next).cloned() else { break };
            let (content, error) = match &tc.args {
                Err(e) => (e.clone(), true),
                Ok(args) if tc.name == CANNOT => {
                    let reason = args["reason"].as_str().unwrap_or("That isn't possible yet.").to_string();
                    if let Some(t) = s.turns.last_mut() {
                        t.answer = reason;
                    }
                    ("told the user".to_string(), false)
                }
                Ok(args) => {
                    c.waits = n;
                    return emit(&json!({ "event": "run", "call": n, "session": s.id, "turn": s.turns.len(), "tool": tc.name, "args": args,
                        "dry_run": s.dry_run, "headless": s.headless }));
                }
            };
            c.more |= error;
            c.results.push(ToolResult { id: tc.id, content, error, images: Vec::new() });
            c.next += 1;
        }
        let (auto, max) = (self.cfg.mode != "plan", self.cfg.max_rounds);
        let Some(s) = self.session.as_mut() else { return };
        let Some(c) = s.calls.take() else { return };
        s.messages.push(Msg::Results(c.results));
        if auto && c.more && s.round < max { self.round() } else { self.finish(None) }
    }

    /// luneod ran a call, or didn't.
    fn result(&mut self, v: &Json) {
        let Some(s) = self.session.as_mut() else { return };
        let Some(c) = s.calls.as_mut().filter(|c| v["call"] == c.waits) else { return };
        let content = v["content"].as_str().unwrap_or("").to_string();
        let error = v["error"] == true;
        let images = v["images"].as_array().into_iter().flatten().filter_map(|i| i.as_str().map(String::from)).collect();
        c.more |= error || v["more"] == true;
        let id = c.calls[c.next].id.clone();
        c.results.push(ToolResult { id, content: content.clone(), error, images });
        c.next += 1;
        // The user said no: what the reply wanted after it doesn't run either.
        let stop = v["stop"] == true;
        if stop {
            for tc in &c.calls[c.next..] {
                c.results.push(ToolResult { id: tc.id.clone(), content: content.clone(), error: true, images: Vec::new() });
            }
        }
        if let Some(e) = v["step"]["effect"].as_str() {
            self.push_step(e.into(), v["step"]["ok"] == true, v["step"]["irreversible"] == true);
        }
        if stop {
            if let Some(s) = self.session.as_mut()
                && let Some(c) = s.calls.take()
            {
                s.messages.push(Msg::Results(c.results));
            }
            self.finish(None);
        } else {
            self.run_calls();
        }
        self.changed();
    }

    /// Adds a step to the current turn; returns its index.
    pub fn push_step(&mut self, effect: String, ok: bool, irreversible: bool) -> usize {
        let Some(t) = self.session.as_mut().and_then(Session::turn) else { return 0 };
        t.steps.push(Step { effect, ok, irreversible, output: None });
        t.steps.len() - 1
    }

    /// Ends the current turn.
    pub fn finish(&mut self, error: Option<String>) {
        let Some(s) = self.session.as_mut() else { return };
        (s.busy, s.calls) = (None, None);
        let (id, headless, n) = (s.id, s.headless, s.turns.len());
        let Some(t) = s.turn() else { return };
        if error.is_some() {
            t.error = error;
        }
        t.done = true;
        t.took = t.started.map(|s| s.elapsed());
        let turn = t.json();
        self.save();
        self.changed();
        self.tell();
        emit(&json!({ "event": "done", "session": id, "headless": headless, "turn": n, "result": turn }));
        if headless {
            self.back_to_chat();
        }
    }

    /// After `luneo ask` the window's conversation is the current one again; the asked one waits for a follow-up.
    fn back_to_chat(&mut self) {
        if !std::mem::take(&mut self.left_chat) {
            return;
        }
        self.claude_kill();
        self.asked = self.session.take();
        self.restore();
        if self.session.is_none() {
            self.session = self.asked.take();
        }
        self.tell();
    }

    /// Ends what runs (its reply is dropped).
    fn cancel(&mut self, why: &str) {
        if !self.session.as_ref().is_some_and(Session::working) {
            return;
        }
        if let Some(w) = &self.worker {
            w.current.store(0, std::sync::atomic::Ordering::Relaxed);
        }
        if self.session.as_ref().is_some_and(|s| s.busy.is_some()) {
            self.claude_kill();
        }
        self.finish(Some(why.into()));
    }

    // Conversations

    fn new_chat(&mut self) {
        self.cancel("cancelled");
        self.session = None;
        self.claude_kill();
        chatlog::set_current(None);
        self.changed();
    }

    fn open_chat(&mut self, id: &str) -> Result<(), String> {
        if self.session.as_ref().is_some_and(|s| s.chat.as_deref() == Some(id)) {
            return Ok(());
        }
        if self.session.as_ref().is_some_and(Session::working) {
            return Err("luneo is still answering: wait or cancel first".into());
        }
        if id.contains(['/', '.']) || chatlog::load(id).is_none() {
            return Err("that conversation is gone".into());
        }
        self.session = None;
        self.claude_kill();
        chatlog::set_current(Some(id));
        self.restore();
        Ok(())
    }

    /// Loads the current conversation when none is in memory (after a restart, after `luneo ask` took the session).
    fn restore(&mut self) {
        if self.session.as_ref().is_some_and(|s| s.chat.is_some() || s.working()) {
            return;
        }
        let Some(chat) = chatlog::current().and_then(|id| chatlog::load(&id)) else { return };
        let mut messages = Vec::new();
        for t in &chat.turns {
            messages.push(Msg::User(t.ask.clone()));
            let answer = if t.answer.is_empty() { t.error.clone().unwrap_or_else(|| "(no answer)".into()) } else { t.answer.clone() };
            messages.push(Msg::Assistant { text: answer, calls: Vec::new(), raw: None });
        }
        self.claude_kill();
        self.session = Some(Session {
            id: new_id(), provider: chat.provider.clone(), model: chat.model.clone(), messages, turns: chatlog::display_turns(&chat), busy: None,
            calls: None, round: 0, dry_run: false, headless: false, claude: chat.claude.clone(), chat: Some(chat.id), carry: None,
        });
        self.changed();
    }

    fn save(&self) {
        let Some(s) = self.session.as_ref() else { return };
        let Some(id) = s.chat.as_deref() else { return };
        let old = chatlog::load(id);
        let now = unix_now();
        let turns = chatlog::turns_of(s, old.as_ref().map_or(&[][..], |c| &c.turns[..]));
        chatlog::save(&chatlog::Chat {
            id: id.to_string(),
            created: old.as_ref().map_or(now, |c| c.created),
            updated: now,
            provider: s.provider.clone(),
            model: s.model.clone(),
            claude: s.claude.clone(),
            turns,
        });
    }

    // What luneod hears

    pub fn changed(&mut self) {
        self.dirty = true;
    }

    /// The state: `from` is the first turn told again (the earlier ones didn't change).
    fn tell(&mut self) {
        self.dirty = false;
        self.told_at = Instant::now();
        let (warm, process) = self.claude_pids();
        let Some(s) = &self.session else {
            self.told = (None, 0);
            return emit(&json!({ "event": "state", "session": null, "warm": warm }));
        };
        let from = if self.told.0 == Some(s.id) { self.told.1.min(s.turns.len()) } else { 0 };
        emit(&json!({ "event": "state", "session": s.id, "provider": s.provider, "model": s.model, "busy": s.working(), "dry_run": s.dry_run,
            "headless": s.headless, "chat": s.chat, "claude": s.claude, "from": from, "turns": s.turns[from..].iter().map(Turn::json).collect::<Vec<_>>(),
            "warm": warm, "process": process }));
        self.told = (Some(s.id), s.turns.iter().take_while(|t| t.done).count());
    }

    fn tell_at(&self) -> Option<Instant> {
        self.dirty.then(|| self.told_at + STATE_EVERY)
    }

    /// How long nothing has to be done.
    pub fn due(&self) -> Option<Duration> {
        [self.tell_at(), self.claude_idle(), self.spare_at].into_iter().flatten().min().map(|t| t.saturating_duration_since(Instant::now()))
    }

    pub fn timers(&mut self) {
        let now = Instant::now();
        if self.tell_at().is_some_and(|t| t <= now) {
            self.tell();
        }
        if self.claude_idle().is_some_and(|t| t <= now) {
            self.claude_kill();
        }
        if self.spare_at.is_some_and(|t| t <= now) {
            self.spare_at = None;
            self.ensure_spare();
        }
    }

    /// luneod is gone: nothing of this stays behind.
    pub fn end(&mut self) {
        self.claude_kill();
        self.drop_spare();
    }
}

/// The questions and answers so far as plain text (for another provider).
fn carry_text(turns: &[Turn]) -> Option<String> {
    let mut out = String::new();
    for t in turns {
        let a = if t.answer.trim().is_empty() { t.error.as_deref().unwrap_or("(no answer)") } else { t.answer.trim() };
        out.push_str(&format!("User: {}\nAssistant: {a}\n\n", t.ask));
    }
    // The newest part when it is long.
    const MAX: usize = 24_000;
    if out.len() > MAX {
        let mut i = out.len() - MAX;
        while !out.is_char_boundary(i) {
            i += 1;
        }
        out = out[i..].to_string();
    }
    (!out.trim().is_empty()).then_some(out)
}

/// A reply that is only `tool_name(args)` (args: `k=v, …`, JSON, or one value for the single
/// required parameter) as a tool call.
fn text_call<'a>(text: &str, mut tools: impl Iterator<Item = &'a Tool>) -> Option<ToolCall> {
    let t = text.trim().trim_matches('`').trim();
    let (name, rest) = t.split_once('(')?;
    let inner = rest.strip_suffix(')')?.trim();
    let tool = tools.find(|x| x.name == name.trim())?;
    let props = tool.schema["properties"].as_object()?;
    let args = if inner.is_empty() {
        json!({})
    } else if inner.starts_with('{') {
        serde_json::from_str::<Json>(inner).ok().filter(Json::is_object)?
    } else if inner.contains('=') || inner.contains(':') {
        let mut m = serde_json::Map::new();
        for part in inner.split(',') {
            let (k, v) = part.split_once('=').or_else(|| part.split_once(':'))?;
            let k = k.trim().trim_matches('"');
            if !props.contains_key(k) {
                return None;
            }
            m.insert(k.to_string(), luneo_proto::value(v.trim().trim_matches('"')));
        }
        Json::Object(m)
    } else {
        let req = tool.schema["required"].as_array().filter(|r| r.len() == 1)?;
        json!({ req[0].as_str()?: luneo_proto::value(inner.trim_matches('"')) })
    };
    Some(ToolCall { id: "text_call".into(), name: tool.name.clone(), args: Ok(args) })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn some_tools() -> Vec<Tool> {
        tools(&json!([
            { "name": "app_monitor", "schema": { "type": "object", "properties": { "monitor": {} }, "required": ["monitor"] } },
            { "name": "audio_volume", "schema": { "type": "object", "properties": { "target": {}, "value": {} } } },
        ]))
    }

    #[test]
    fn calls_written_as_text() {
        let ts = some_tools();
        let args = |t: &str| text_call(t, ts.iter()).map(|c| c.args.unwrap());
        assert_eq!(args("app_monitor(3)"), Some(json!({ "monitor": 3 })));
        assert_eq!(args("`audio_volume(target=input, value=40)`"), Some(json!({ "target": "input", "value": 40 })));
        assert_eq!(args("Ich habe das gemacht (fertig)."), None);
        assert_eq!(args("audio_volume(bogus=1)"), None);
    }

    #[test]
    fn a_refused_call_ends_the_request() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut m = Mind::new(tx);
        let call = |n: &str| ToolCall { id: n.into(), name: n.into(), args: Ok(json!({})) };
        m.session = Some(Session {
            id: 5, provider: "p".into(), model: "m".into(), messages: Vec::new(), turns: vec![Turn::default()], busy: None,
            calls: Some(Calls { calls: vec![call("a"), call("b")], next: 0, results: Vec::new(), more: false, waits: 0 }), round: 1, dry_run: false,
            headless: true, claude: None, chat: None, carry: None,
        });
        m.run_calls();
        let n = m.session.as_ref().unwrap().calls.as_ref().unwrap().waits;
        // An answer to an earlier call counts for nothing.
        m.line(json!({ "cmd": "result", "call": n + 7, "content": "x" }));
        assert!(m.session.as_ref().unwrap().working());
        m.line(json!({ "cmd": "result", "call": n, "content": "not done", "error": true, "stop": true, "step": { "effect": "not done: a", "ok": false } }));
        let s = m.session.as_ref().unwrap();
        assert!(!s.working() && s.turns[0].done && s.turns[0].steps.len() == 1);
        assert!(matches!(&s.messages[0], Msg::Results(r) if r.len() == 2 && r[1].error));
    }

    /// The first news after the start is told, too (it once stayed due for ever and kept the loop spinning).
    #[test]
    fn first_state_is_told() {
        let (tx, _rx) = std::sync::mpsc::channel();
        let mut m = Mind::new(tx);
        m.changed();
        std::thread::sleep(m.due().expect("due"));
        m.timers();
        assert!(!m.dirty && m.due().is_none());
    }

    #[test]
    fn earlier_answers_for_another_provider() {
        assert!(carry_text(&[]).is_none());
        let t = carry_text(&[Turn { ask: "hi".into(), error: Some("HTTP 500".into()), ..Turn::default() }]).unwrap();
        assert_eq!(t, "User: hi\nAssistant: HTTP 500\n\n");
    }
}
