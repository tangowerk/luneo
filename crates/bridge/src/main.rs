//! luneo-bridge (B-115, docs/b115-companion.md): paired companion devices (a tablet) reach
//! luneod over the network. WebSocket over TLS with a self-signed certificate the device pins;
//! each device connection becomes its own luneod client, limited to an allowlist.
//!
//! `luneo-bridge serve` is started by luneod while `[companion] enabled`; `pair`, `list` and
//! `revoke` are what `luneo companion …` runs.

use std::net::{IpAddr, TcpListener};
use std::process::ExitCode;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use openssl::ssl::{SslAcceptor, SslMethod};
use serde_json::{Value as Json, json};

mod conn;
mod policy;
mod store;

const USAGE: &str = "\
usage: luneo companion <command>   (luneo-bridge <command>)

  pair [--read-only] [--print]  show a QR code to pair a device (valid 5 minutes); --read-only:
                                the device only sees, it can't change anything; --print: print the
                                pairing data as JSON and return at once
  pair --close                  close an open pairing code at once
  list [--json]                 paired devices and which are connected
  revoke <device>               remove a device; its connection ends at once
  serve --socket PATH --port N --listen LIST [--notify-bodies]
                                the network side (luneod starts it while [companion] enabled)";

/// Open connections at most (each is a thread and a luneod client).
const MAX_CONNS: usize = 16;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let r = match args.first().map(String::as_str) {
        Some("serve") => serve(&args[1..]),
        Some("pair") => pair(&args[1..]),
        Some("list") => list(args.iter().any(|a| a == "--json")),
        Some("revoke") => match args.get(1) {
            Some(id) => revoke(id),
            None => Err("usage: luneo companion revoke <device>".into()),
        },
        Some("-V" | "--version" | "version") => {
            println!("luneo-bridge {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        _ => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
    };
    match r {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("luneo companion: {e}");
            ExitCode::FAILURE
        }
    }
}

fn opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).map(String::as_str)
}

// ---------------------------------------------------------------------------------------------
// serve

fn serve(args: &[String]) -> Result<(), String> {
    // Ends with luneod, which started it.
    // SAFETY: plain prctl.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    let socket = opt(args, "--socket").map(std::path::PathBuf::from).map_or_else(luneo_proto::socket_path, Ok)?;
    let port: u16 = opt(args, "--port").unwrap_or("4717").parse().map_err(|_| "--port: not a port number")?;
    let nets = policy::parse_listen(opt(args, "--listen").unwrap_or("tailscale,lan"))?;
    if nets.is_empty() {
        return Err("--listen: nothing allowed".into());
    }
    let bodies = args.iter().any(|a| a == "--notify-bodies");
    let cert = store::cert()?;
    let mut b = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server()).map_err(|e| e.to_string())?;
    b.set_private_key(&cert.key).map_err(|e| e.to_string())?;
    b.set_certificate(&cert.cert).map_err(|e| e.to_string())?;
    b.check_private_key().map_err(|e| e.to_string())?;
    let acceptor = Arc::new(b.build());
    let listener = TcpListener::bind(("::", port)).or_else(|_| TcpListener::bind(("0.0.0.0", port))).map_err(|e| format!("port {port}: {e}"))?;
    eprintln!("luneo-bridge: listening on port {port} for {:?}, certificate {}", nets, cert.fingerprint);
    let shared = Arc::new(conn::Shared {
        socket,
        bodies,
        devices: Mutex::new(store::load_devices()),
        wakers: Mutex::new(Default::default()),
        open: AtomicUsize::new(0),
    });
    watch_store(shared.clone());
    let next = AtomicU64::new(1);
    let mut refused = 0u32;
    for s in listener.incoming() {
        let Ok(s) = s else { continue };
        let Ok(peer) = s.peer_addr() else { continue };
        if !policy::allowed(&nets, peer.ip()) {
            // Logged a few times, not for every probe.
            if refused < 20 {
                eprintln!("luneo-bridge: {}: refused (not in listen)", peer.ip());
            }
            refused += 1;
            continue;
        }
        if shared.open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNS {
            shared.open.fetch_sub(1, Ordering::SeqCst);
            eprintln!("luneo-bridge: {}: refused (too many connections)", peer.ip());
            continue;
        }
        let (shared, acceptor) = (shared.clone(), acceptor.clone());
        let id = next.fetch_add(1, Ordering::SeqCst);
        let spawned = std::thread::Builder::new().name(format!("conn-{id}")).spawn(move || {
            let _slot = conn::Slot(&shared.open);
            conn::run(shared.clone(), acceptor, s, peer, id);
        });
        if spawned.is_err() {
            eprintln!("luneo-bridge: no thread for a connection");
        }
    }
    Ok(())
}

/// Reloads the devices when the store changes (pair, revoke) and lets every connection check
/// its device again.
fn watch_store(shared: Arc<conn::Shared>) {
    use inotify::{Inotify, WatchMask};
    let dir = store::dir();
    let ino = Inotify::init().and_then(|i| i.watches().add(&dir, WatchMask::MOVED_TO | WatchMask::CLOSE_WRITE | WatchMask::DELETE).map(|_| i));
    let mut ino = match ino {
        Ok(i) => i,
        Err(e) => {
            eprintln!("luneo-bridge: store not watched ({e}); revoke takes effect on the next connect");
            return;
        }
    };
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        loop {
            let Ok(events) = ino.read_events_blocking(&mut buf) else { return };
            if events.into_iter().any(|e| e.name.is_some_and(|n| n == "devices.json")) {
                *shared.devices.lock().expect("devices") = store::load_devices();
                shared.wake_all();
            }
        }
    });
}

// ---------------------------------------------------------------------------------------------
// CLI

/// luneod's introspect `.companion` (config and connected devices).
fn daemon_companion() -> Result<Json, String> {
    use std::io::{BufRead, BufReader, Write};
    let path = luneo_proto::socket_path()?;
    let mut s = std::os::unix::net::UnixStream::connect(&path).map_err(|e| format!("luneod not reachable at {}: {e}", path.display()))?;
    s.write_all(b"{\"id\":1,\"method\":\"introspect\"}\n").map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s).read_line(&mut line).map_err(|e| e.to_string())?;
    let v: Json = serde_json::from_str(&line).map_err(|e| e.to_string())?;
    Ok(v["result"]["companion"].clone())
}

/// This machine's addresses a device may use, by the listen setting (LAN first).
fn hosts(nets: &[policy::Net]) -> Vec<String> {
    let mut out: Vec<IpAddr> = Vec::new();
    let mut ifs: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: getifaddrs fills a list we free below; entries are only read.
    unsafe {
        if libc::getifaddrs(&mut ifs) == 0 {
            let mut p = ifs;
            while !p.is_null() {
                let a = (*p).ifa_addr;
                if !a.is_null() {
                    let ip = match (*a).sa_family as i32 {
                        libc::AF_INET => {
                            let s = &*(a as *const libc::sockaddr_in);
                            Some(IpAddr::from(u32::from_be(s.sin_addr.s_addr).to_be_bytes()))
                        }
                        libc::AF_INET6 => {
                            let s = &*(a as *const libc::sockaddr_in6);
                            Some(IpAddr::from(s.sin6_addr.s6_addr))
                        }
                        _ => None,
                    };
                    // Link-local IPv6 needs a scope id a QR code can't carry.
                    if let Some(ip) = ip.filter(|ip| !matches!(ip, IpAddr::V6(v) if v.segments()[0] & 0xffc0 == 0xfe80))
                        && policy::allowed(nets, ip)
                        && !out.contains(&ip)
                    {
                        out.push(ip);
                    }
                }
                p = (*p).ifa_next;
            }
            libc::freeifaddrs(ifs);
        }
    }
    out.sort_by_key(|ip| (policy::is_tailscale(*ip), ip.is_ipv6()));
    out.iter().map(IpAddr::to_string).collect()
}

fn pair(args: &[String]) -> Result<(), String> {
    if args.iter().any(|a| a == "--close") {
        let lock = store::lock()?;
        store::close_pairing(&lock);
        return Ok(());
    }
    let c = daemon_companion()?;
    if c["enabled"] != true {
        return Err("companion devices are off: set enabled = true under [companion] in luneo.toml".into());
    }
    let port = c["port"].as_u64().unwrap_or(4717);
    let listen: Vec<String> = c["listen"].as_array().map(|v| v.iter().filter_map(|x| x.as_str().map(String::from)).collect()).unwrap_or_default();
    let nets = policy::parse_listen(&listen.join(","))?;
    let cert = store::cert()?;
    let scopes = if args.iter().any(|a| a == "--read-only") { vec![store::READ.into()] } else { vec![store::READ.into(), store::CONTROL.into()] };
    let h = hosts(&nets);
    if h.is_empty() {
        return Err(format!("no address of this machine matches listen = {listen:?}"));
    }
    let before: Vec<String> = store::load_devices().devices.into_iter().map(|d| d.id).collect();
    let (code, expires) = {
        let lock = store::lock()?;
        store::open_pairing(scopes, &lock)?
    };
    let qr = json!({ "v": luneo_proto::COMPANION_PROTOCOL, "h": h, "p": port, "fp": cert.fingerprint, "c": code });
    if args.iter().any(|a| a == "--print") {
        println!("{}", json!({ "qr": qr.to_string(), "code": code, "hosts": h, "port": port, "fingerprint": cert.fingerprint, "expires": expires }));
        return Ok(());
    }
    let q = qrcode::QrCode::new(qr.to_string().as_bytes()).map_err(|e| e.to_string())?;
    let img = q.render::<qrcode::render::unicode::Dense1x2>().dark_color(qrcode::render::unicode::Dense1x2::Light).light_color(qrcode::render::unicode::Dense1x2::Dark).quiet_zone(true).build();
    println!("{img}");
    println!("Scan this with the luneo companion app (valid 5 minutes).");
    println!("  code        {code}");
    println!("  addresses   {} (port {port})", h.join(", "));
    println!("  certificate {}", cert.fingerprint);
    if c["bridge"].is_null() {
        println!("  (the bridge isn't running yet: luneod starts it in a moment)");
    }
    // Ctrl+C closes the code at once instead of leaving it open for its 5 minutes.
    static STOP: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    extern "C" fn on_signal(_: libc::c_int) {
        STOP.store(true, Ordering::SeqCst);
    }
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGINT, on_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGTERM, on_signal as *const () as libc::sighandler_t);
    }
    loop {
        std::thread::sleep(Duration::from_millis(500));
        if STOP.load(Ordering::SeqCst) {
            let lock = store::lock()?;
            store::close_pairing(&lock);
            return Err("cancelled; the code is no longer valid".into());
        }
        let now = store::load_devices();
        if let Some(d) = now.devices.iter().find(|d| !before.contains(&d.id)) {
            println!("Paired: {} ({})", d.name, d.id);
            return Ok(());
        }
        if !store::dir().join("pairing.json").exists() {
            return Err("the code is no longer valid (too many wrong tries)".into());
        }
        if store::now() > expires {
            let lock = store::lock()?;
            store::close_pairing(&lock);
            return Err("the code expired; run luneo companion pair again".into());
        }
    }
}

fn list(raw: bool) -> Result<(), String> {
    let all = store::load_devices();
    let connected = daemon_companion().map(|c| c["devices"].clone()).unwrap_or(Json::Null);
    let online = |id: &str| connected.as_array().is_some_and(|v| v.iter().any(|d| d["device"] == id));
    if raw {
        let v: Vec<Json> = all
            .devices
            .iter()
            .map(|d| json!({ "device": d.id, "name": d.name, "scopes": d.scopes, "paired": d.paired, "last_seen": d.last_seen, "connected": online(&d.id) }))
            .collect();
        println!("{}", serde_json::to_string_pretty(&v).unwrap_or_default());
        return Ok(());
    }
    if all.devices.is_empty() {
        println!("No paired devices (luneo companion pair).");
    }
    for d in &all.devices {
        let state = if online(&d.id) { "connected".to_string() } else { d.last_seen.map_or("never connected".into(), |t| format!("last seen {}", ago(t))) };
        println!("{:<20} {:<24} {:<14} {state}", d.id, d.name, d.scopes.join("+"));
    }
    Ok(())
}

fn ago(t: u64) -> String {
    let s = store::now().saturating_sub(t);
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", s / 60),
        3600..86400 => format!("{} h ago", s / 3600),
        _ => format!("{} days ago", s / 86400),
    }
}

fn revoke(id: &str) -> Result<(), String> {
    if store::revoke(id)? {
        println!("Removed {id}.");
        Ok(())
    } else {
        Err(format!("no paired device {id:?} (luneo companion list)"))
    }
}
