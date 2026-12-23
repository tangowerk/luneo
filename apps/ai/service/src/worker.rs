//! The AI worker thread: HTTP requests (streamed) and Secret Service lookups, so the event
//! loop never blocks on the network. Jobs come in over a channel; results go back to the loop
//! through its channel. Text deltas are batched (~40 ms) to keep redraws calm.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::llm::{self, Req, Turn};
use crate::{Ev, secret};

/// Minimum spacing of text deltas sent to the loop.
const DELTA_EVERY: Duration = Duration::from_millis(40);

pub enum Job {
    Chat {
        seq: u64,
        /// Provider name: Secret Service lookup when `key` is wanted.
        provider: String,
        want_key: bool,
        req: Box<Req>,
    },
    StoreKey {
        req: u64,
        provider: String,
        key: String,
    },
}

pub enum Event {
    Delta { seq: u64, text: String },
    Done { seq: u64, result: Result<Turn, String> },
    KeyStored { req: u64, result: Result<(), String> },
}

pub struct Worker {
    tx: mpsc::Sender<Job>,
    /// Generation of the request the loop still wants; older ones stop reading.
    pub current: Arc<AtomicU64>,
}

impl Worker {
    pub fn start(events: mpsc::Sender<Ev>) -> Result<Worker, String> {
        let (tx, rx) = mpsc::channel::<Job>();
        let current = Arc::new(AtomicU64::new(0));
        let cur = current.clone();
        std::thread::Builder::new()
            .name("luneo-ai".into())
            .spawn(move || run(rx, events, cur))
            .map_err(|e| format!("AI worker: {e}"))?;
        Ok(Worker { tx, current })
    }

    pub fn send(&self, job: Job) -> Result<(), String> {
        self.tx.send(job).map_err(|_| "AI worker stopped".to_string())
    }
}

/// What goes to the models and comes back is written to the log.
pub fn debug() -> bool {
    std::env::var_os("LUNEO_AI_DEBUG").is_some()
}

fn agent() -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .http_status_as_error(false)
        .timeout_connect(Some(Duration::from_secs(8)))
        .timeout_recv_response(Some(Duration::from_secs(120)))
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

fn run(rx: mpsc::Receiver<Job>, events: mpsc::Sender<Ev>, current: Arc<AtomicU64>) {
    let agent = agent();
    let mut keys: HashMap<String, String> = HashMap::new();
    while let Ok(job) = rx.recv() {
        match job {
            Job::StoreKey { req, provider, key } => {
                let result = secret::store(&provider, &key);
                if result.is_ok() {
                    keys.insert(provider, key);
                }
                let _ = events.send(Ev::Worker(Event::KeyStored { req, result }));
            }
            Job::Chat { seq, provider, want_key, mut req } => {
                if current.load(Ordering::Relaxed) != seq {
                    continue;
                }
                if want_key && req.key.is_none() {
                    let key = match keys.get(&provider) {
                        Some(k) => Ok(Some(k.clone())),
                        None => secret::lookup(&provider),
                    };
                    match key {
                        Ok(Some(k)) => {
                            keys.insert(provider.clone(), k.clone());
                            req.key = Some(k);
                        }
                        Ok(None) => {}
                        Err(e) => {
                            let _ = events.send(Ev::Worker(Event::Done { seq, result: Err(e) }));
                            continue;
                        }
                    }
                }
                let result = chat(&agent, seq, &req, &events, &current);
                if let Err(e) = &result
                    && e.starts_with("HTTP 401")
                {
                    keys.remove(&provider); // re-read after the user fixed it
                }
                let _ = events.send(Ev::Worker(Event::Done { seq, result }));
            }
        }
    }
}

/// One streamed model call; text deltas go to `events`.
fn chat(agent: &ureq::Agent, seq: u64, req: &Req, events: &mpsc::Sender<Ev>, current: &AtomicU64) -> Result<Turn, String> {
    let (url, headers, body) = llm::build(req);
    if debug() {
        eprintln!("luneo-mind: → {url}\n{}", serde_json::to_string_pretty(&body).unwrap_or_default());
    }
    let mut r = agent.post(&url);
    for (k, v) in &headers {
        r = r.header(k, v);
    }
    let resp = r.send(body.to_string()).map_err(|e| format!("{}: {e}", host(&url)))?;
    let status = resp.status().as_u16();
    let mut reader = BufReader::new(resp.into_body().into_reader());
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = reader.by_ref().take(64 * 1024).read_to_string(&mut text);
        if status == 401 && req.key.is_none() {
            return Err("HTTP 401: no API key (set one in Setup → AI, or secret-tool store --label=luneo service luneo provider …)".to_string());
        }
        return Err(llm::error_message(status, &text));
    }
    let mut stream = llm::Stream::new(req.api);
    let mut pending = String::new();
    let mut last = Instant::now();
    let mut line = String::new();
    loop {
        line.clear();
        let n = reader.read_line(&mut line).map_err(|e| format!("reading the reply: {e}"))?;
        if n == 0 {
            break;
        }
        if current.load(Ordering::Relaxed) != seq {
            return Err("cancelled".into());
        }
        if let Some(t) = stream.line(line.trim_end()) {
            pending.push_str(&t);
            if last.elapsed() >= DELTA_EVERY {
                let _ = events.send(Ev::Worker(Event::Delta { seq, text: std::mem::take(&mut pending) }));
                last = Instant::now();
            }
        }
    }
    if !pending.is_empty() {
        let _ = events.send(Ev::Worker(Event::Delta { seq, text: pending }));
    }
    let turn = stream.finish()?;
    if debug() {
        eprintln!("luneo-mind: ← {:?} {:?} stop {:?}", turn.text, turn.calls, turn.stop);
    }
    Ok(turn)
}

fn host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    rest.split('/').next().unwrap_or(rest)
}

/// One blocking model call without tools and without streaming to the loop (digests, B-060):
/// run it on its own thread. Looks the key up itself.
pub fn complete(provider: &str, want_key: bool, mut req: Req) -> Result<String, String> {
    if want_key && req.key.is_none() {
        req.key = secret::lookup(provider)?;
    }
    let (url, headers, body) = llm::build(&req);
    let mut r = agent().post(&url);
    for (k, v) in &headers {
        r = r.header(k, v);
    }
    let resp = r.send(body.to_string()).map_err(|e| format!("{}: {e}", host(&url)))?;
    let status = resp.status().as_u16();
    let mut reader = BufReader::new(resp.into_body().into_reader());
    if !(200..300).contains(&status) {
        let mut text = String::new();
        let _ = reader.by_ref().take(64 * 1024).read_to_string(&mut text);
        return Err(llm::error_message(status, &text));
    }
    let mut stream = llm::Stream::new(req.api);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).map_err(|e| format!("reading the reply: {e}"))? == 0 {
            break;
        }
        let _ = stream.line(line.trim_end());
    }
    Ok(stream.finish()?.text)
}
