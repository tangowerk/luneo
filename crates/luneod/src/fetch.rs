//! Small HTTP(S) downloads off the event loop (media covers B-009, images copied from browsers
//! as HTML B-069): one worker thread, started on the first request; each result comes back to
//! its callback on the loop. Only `image/*` bodies (or no content type) up to the given size.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc;
use std::time::Duration;

use crate::app::App;

type Done = Box<dyn FnOnce(&mut App, Result<Vec<u8>, String>)>;

struct Req {
    id: u64,
    url: String,
    max: u64,
    /// Only hosts on the internet, no redirects (URLs out of copied HTML: a page must not make luneod
    /// reach into the LAN or localhost).
    public: bool,
}

#[derive(Default)]
struct Worker {
    tx: Option<mpsc::Sender<Req>>,
    next: u64,
    waiting: HashMap<u64, Done>,
}

thread_local! {
    static W: RefCell<Worker> = RefCell::new(Worker::default());
}

pub fn is_remote(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("http://")
}

/// Downloads the image at `url` (at most `max` bytes); `done` runs on the loop.
pub fn image(app: &mut App, url: &str, max: u64, done: impl FnOnce(&mut App, Result<Vec<u8>, String>) + 'static) {
    request(app, url, max, false, done);
}

/// Like `image`, for URLs from untrusted content: public addresses only, no redirects.
pub fn image_public(app: &mut App, url: &str, max: u64, done: impl FnOnce(&mut App, Result<Vec<u8>, String>) + 'static) {
    request(app, url, max, true, done);
}

fn request(app: &mut App, url: &str, max: u64, public: bool, done: impl FnOnce(&mut App, Result<Vec<u8>, String>) + 'static) {
    if W.with(|w| w.borrow().tx.is_none())
        && let Err(e) = start(app)
    {
        done(app, Err(e));
        return;
    }
    W.with(|w| {
        let mut w = w.borrow_mut();
        w.next += 1;
        let id = w.next;
        w.waiting.insert(id, Box::new(done));
        if let Some(tx) = &w.tx {
            let _ = tx.send(Req { id, url: url.to_string(), max, public });
        }
    });
}

fn start(app: &mut App) -> Result<(), String> {
    let (done_tx, done_rx) = calloop::channel::channel::<(u64, Result<Vec<u8>, String>)>();
    let (tx, rx) = mpsc::channel::<Req>();
    app.handle()
        .insert_source(done_rx, |ev, _, app: &mut App| {
            if let calloop::channel::Event::Msg((id, res)) = ev
                && let Some(f) = W.with(|w| w.borrow_mut().waiting.remove(&id))
            {
                f(app, res);
            }
        })
        .map_err(|e| format!("fetch source: {e}"))?;
    std::thread::Builder::new()
        .name("luneo-fetch".into())
        .spawn(move || {
            let agent = agent();
            let strict: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(15)))
                .max_redirects(0)
                .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
                // ureq never picks the provider by itself: without this an https URL panics.
                .tls_config(ureq::tls::TlsConfig::builder().provider(ureq::tls::TlsProvider::NativeTls).root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
                .build()
                .into();
            while let Ok(r) = rx.recv() {
                let res = if r.public {
                    public_host(&r.url).and_then(|_| get(&strict, &r.url, r.max))
                } else {
                    get(&agent, &r.url, r.max)
                };
                if done_tx.send((r.id, res)).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| format!("fetch thread: {e}"))?;
    W.with(|w| w.borrow_mut().tx = Some(tx));
    Ok(())
}

fn agent() -> ureq::Agent {
    agent_with(Duration::from_secs(15))
}

/// An HTTPS agent whose requests give up after `timeout`.
pub(crate) fn agent_with(timeout: Duration) -> ureq::Agent {
    use ureq::tls::{RootCerts, TlsConfig, TlsProvider};
    ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .user_agent(concat!("luneo/", env!("CARGO_PKG_VERSION")))
        .tls_config(TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build())
        .build()
        .into()
}

/// Refuses URLs whose host resolves to a loopback, private, link-local or otherwise local address.
fn public_host(url: &str) -> Result<(), String> {
    use std::net::{IpAddr, ToSocketAddrs};
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let auth = rest.split(['/', '?', '#']).next().unwrap_or("");
    let auth = auth.rsplit_once('@').map_or(auth, |(_, h)| h);
    let (host, port) = match auth.strip_prefix('[') {
        Some(v6) => {
            let (h, p) = v6.split_once(']').unwrap_or((v6, ""));
            (h, p.strip_prefix(':'))
        }
        None => match auth.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (auth, None),
        },
    };
    let port: u16 = port.and_then(|p| p.parse().ok()).unwrap_or(if url.starts_with("https") { 443 } else { 80 });
    let addrs: Vec<_> = (host, port).to_socket_addrs().map_err(|e| format!("{host}: {e}"))?.collect();
    let local = |ip: IpAddr| match ip {
        IpAddr::V4(v) => {
            v.is_loopback() || v.is_private() || v.is_link_local() || v.is_unspecified() || v.is_broadcast()
                || v.octets()[0] == 100 && (64..128).contains(&v.octets()[1]) // CGNAT (Tailscale)
        }
        IpAddr::V6(v) => {
            v.is_loopback()
                || v.is_unspecified()
                || (v.segments()[0] & 0xfe00) == 0xfc00
                || (v.segments()[0] & 0xffc0) == 0xfe80
                || v.to_ipv4_mapped().is_some_and(|m| m.is_loopback() || m.is_private() || m.is_link_local())
        }
    };
    if addrs.is_empty() || addrs.iter().any(|a| local(a.ip())) {
        return Err(format!("{host} is not a public address"));
    }
    Ok(())
}

fn get(agent: &ureq::Agent, url: &str, max: u64) -> Result<Vec<u8>, String> {
    use std::io::Read;
    let resp = agent.get(url).call().map_err(|e| e.to_string())?;
    let ctype = resp.headers().get("content-type").and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    if !ctype.is_empty() && !ctype.starts_with("image/") {
        return Err(format!("not an image ({ctype})"));
    }
    let mut data = Vec::new();
    resp.into_body().into_reader().take(max + 1).read_to_end(&mut data).map_err(|e| e.to_string())?;
    if data.len() as u64 > max {
        return Err(format!("larger than {} MB", max >> 20));
    }
    Ok(data)
}
