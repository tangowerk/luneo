//! HTTP (47989) and HTTPS (47984) of the host (notes/stream/protocol.md 2): /serverinfo,
//! pairing, the app list, launching and cancelling. One request per connection, a thread each
//! (the pairing's first request waits for the PIN as long as the person takes).

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use openssl::ssl::{SslAcceptor, SslMethod, SslVerifyMode};

use crate::host::{Host, Launch};
use crate::ident::hex;

pub const HTTP_PORT: u16 = 47989;
pub const HTTPS_PORT: u16 = 47984;
/// Sunshine's version strings: the negative fourth part switches clients to Sunshine's protocol.
const APP_VERSION: &str = "7.1.431.-1";
const GFE_VERSION: &str = "3.23.0.74";

/// A parsed request: path and query pairs.
pub struct Req {
    pub path: String,
    pub query: Vec<(String, String)>,
}

impl Req {
    pub fn get(&self, k: &str) -> Option<&str> {
        self.query.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'%' if i + 2 < b.len() => {
                match u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or("zz"), 16) {
                    Ok(v) => {
                        out.push(v);
                        i += 3;
                        continue;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The request line's target ("/pair?a=1&b=2").
pub fn parse_target(target: &str) -> Req {
    let (path, q) = target.split_once('?').unwrap_or((target, ""));
    let query = q
        .split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (unescape(k), unescape(v))
        })
        .collect();
    Req { path: path.to_string(), query }
}

/// Reads a request head; None when it isn't a GET we understand.
fn read_req(r: &mut impl Read) -> Option<Req> {
    let mut br = BufReader::new(r);
    let mut line = String::new();
    br.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let (method, target) = (it.next()?, it.next()?);
    // The rest of the head (no bodies in this protocol).
    loop {
        let mut h = String::new();
        if br.read_line(&mut h).ok()? == 0 || h == "\r\n" || h == "\n" {
            break;
        }
    }
    (method == "GET").then(|| parse_target(target))
}

pub struct Resp {
    pub status: u16,
    pub ctype: &'static str,
    pub body: Vec<u8>,
}

fn xml(inner: &str) -> Resp {
    let body = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"200\">{inner}</root>");
    Resp { status: 200, ctype: "application/xml", body: body.into_bytes() }
}

fn xml_err(code: u16, query: &str, msg: &str) -> Resp {
    let body = format!(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<root status_code=\"{code}\" query=\"{}\" status_message=\"{}\"/>",
        esc(query),
        esc(msg)
    );
    Resp { status: 200, ctype: "application/xml", body: body.into_bytes() }
}

pub fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;").replace('\'', "&apos;")
}

fn write_resp(w: &mut impl Write, r: &Resp) {
    let reason = if r.status == 200 { "OK" } else { "Not Found" };
    let head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        r.status,
        r.ctype,
        r.body.len()
    );
    let _ = w.write_all(head.as_bytes());
    let _ = w.write_all(&r.body);
    let _ = w.flush();
}

/// Starts both listeners on `bind` (an address without port).
pub fn serve(host: Arc<Host>, bind: std::net::IpAddr) -> Result<(), String> {
    let plain = TcpListener::bind(SocketAddr::new(bind, HTTP_PORT)).map_err(|e| format!("port {HTTP_PORT}: {e}"))?;
    let tls = TcpListener::bind(SocketAddr::new(bind, HTTPS_PORT)).map_err(|e| format!("port {HTTPS_PORT}: {e}"))?;
    let acceptor = {
        let mut a = SslAcceptor::mozilla_intermediate_v5(SslMethod::tls_server()).map_err(|e| e.to_string())?;
        a.set_private_key(&host.ident.key).map_err(|e| e.to_string())?;
        a.set_certificate(&host.ident.cert).map_err(|e| e.to_string())?;
        // Any client certificate is taken at the handshake; it is checked against the paired
        // devices per request (protocol.md 2.2).
        a.set_verify_callback(SslVerifyMode::PEER, |_, _| true);
        Arc::new(a.build())
    };
    let h = host.clone();
    std::thread::Builder::new()
        .name("http".into())
        .spawn(move || {
            for s in plain.incoming().flatten() {
                if !s.peer_addr().is_ok_and(|a| crate::net::allowed(a.ip())) {
                    continue;
                }
                let h = h.clone();
                std::thread::spawn(move || plain_conn(&h, s));
            }
        })
        .map_err(|e| e.to_string())?;
    std::thread::Builder::new()
        .name("https".into())
        .spawn(move || {
            for s in tls.incoming().flatten() {
                if !s.peer_addr().is_ok_and(|a| crate::net::allowed(a.ip())) {
                    continue;
                }
                let (h, a) = (host.clone(), acceptor.clone());
                std::thread::spawn(move || tls_conn(&h, &a, s));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

fn plain_conn(host: &Host, mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let local = s.local_addr().ok();
    let Some(req) = read_req(&mut s) else { return };
    let r = route(host, &req, None, local, s.peer_addr().ok(), false);
    write_resp(&mut s, &r);
}

fn tls_conn(host: &Host, acc: &SslAcceptor, s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let local = s.local_addr().ok();
    let peer = s.peer_addr().ok();
    let mut t = match acc.accept(s) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("luneo-stream: TLS from {peer:?}: {e}");
            return;
        }
    };
    let der = t.ssl().peer_certificate().and_then(|c| c.to_der().ok());
    let Some(req) = read_req(&mut t) else { return };
    let r = route(host, &req, der.as_deref(), local, peer, true);
    write_resp(&mut t, &r);
    let _ = t.shutdown();
}

fn route(host: &Host, req: &Req, cert: Option<&[u8]>, local: Option<SocketAddr>, peer: Option<SocketAddr>, tls: bool) -> Resp {
    let device = cert.and_then(|c| host.device_by_cert(c));
    match (req.path.as_str(), tls) {
        ("/serverinfo", _) => serverinfo(host, device.as_ref().map(|d| d.id.as_str()), local, tls),
        ("/pair", false) => pair(host, req),
        ("/pair", true) if req.get("phrase") == Some("pairchallenge") => {
            if device.is_some() { xml("<paired>1</paired>") } else { xml("<paired>0</paired>") }
        }
        ("/unpair", false) => {
            host.pair_abort();
            xml("")
        }
        (path, true) => {
            let Some(d) = device else {
                return xml_err(401, path, "The client is not authorized. Certificate verification failed.");
            };
            match path {
                "/applist" => {
                    host.emit(serde_json::json!({"event": "applist"}));
                    applist(host)
                }
                "/appasset" => match req.get("appid").and_then(|a| a.parse::<u32>().ok()).and_then(|id| host.art(id)) {
                    Some(png) => Resp { status: 200, ctype: "image/png", body: png },
                    None => Resp { status: 404, ctype: "text/plain", body: Vec::new() },
                },
                "/launch" | "/resume" => launch(host, req, &d.id, &d.name, (local, peer), path == "/resume"),
                "/cancel" => {
                    host.cancel(&d.id);
                    xml("<cancel>1</cancel>")
                }
                _ => xml_err(404, path, "Not Found"),
            }
        }
        (path, false) => xml_err(404, path, "Not Found"),
    }
}

fn serverinfo(host: &Host, device: Option<&str>, local: Option<SocketAddr>, tls: bool) -> Resp {
    let game = device.and_then(|d| host.running_app(d)).unwrap_or(0);
    let ip = match local {
        Some(SocketAddr::V4(a)) => a.ip().to_string(),
        Some(SocketAddr::V6(a)) => a.ip().to_ipv4_mapped().map_or("127.0.0.1".into(), |v| v.to_string()),
        None => "127.0.0.1".into(),
    };
    xml(&format!(
        "<hostname>{}</hostname><appversion>{APP_VERSION}</appversion><GfeVersion>{GFE_VERSION}</GfeVersion>\
         <uniqueid>{}</uniqueid><HttpsPort>{HTTPS_PORT}</HttpsPort><ExternalPort>{HTTP_PORT}</ExternalPort>\
         <MaxLumaPixelsHEVC>{}</MaxLumaPixelsHEVC><mac>00:00:00:00:00:00</mac><LocalIP>{ip}</LocalIP>\
         <ServerCodecModeSupport>{}</ServerCodecModeSupport><PairStatus>{}</PairStatus>\
         <currentgame>{game}</currentgame><state>{}</state>",
        esc(&host.name),
        host.ident.uuid,
        if host.hevc { 1869449984u64 } else { 0 },
        if host.hevc { 0x101 } else { 0x1 },
        (tls && device.is_some()) as u8,
        if game > 0 { "SUNSHINE_SERVER_BUSY" } else { "SUNSHINE_SERVER_FREE" },
    ))
}

fn pair(host: &Host, req: &Req) -> Resp {
    let name = req.get("devicename").unwrap_or("Moonlight").to_string();
    let r = if req.get("phrase") == Some("getservercert") {
        let (Some(salt), Some(cert)) = (req.get("salt"), req.get("clientcert")) else {
            return xml_err(400, "/pair", "missing salt or clientcert");
        };
        host.pair_start(&name, salt, cert).map(|h| format!("<paired>1</paired><plaincert>{h}</plaincert>"))
    } else if let Some(c) = req.get("clientchallenge") {
        host.pair_step(|s, id| s.challenge(c, id)).map(|h| format!("<paired>1</paired><challengeresponse>{h}</challengeresponse>"))
    } else if let Some(c) = req.get("serverchallengeresp") {
        host.pair_step(|s, id| s.server_challenge_resp(c, id))
            .map(|h| format!("<paired>1</paired><pairingsecret>{h}</pairingsecret>"))
    } else if let Some(c) = req.get("clientpairingsecret") {
        host.pair_finish(c).map(|()| "<paired>1</paired>".to_string())
    } else {
        Err("unknown pairing step".into())
    };
    match r {
        Ok(inner) => xml(&inner),
        Err(e) => {
            eprintln!("luneo-stream: pairing with {name}: {e}");
            xml("<paired>0</paired>")
        }
    }
}

fn applist(host: &Host) -> Resp {
    let apps: String = host
        .apps()
        .iter()
        .map(|(id, title)| format!("<App><IsHdrSupported>0</IsHdrSupported><AppTitle>{}</AppTitle><ID>{id}</ID></App>", esc(title)))
        .collect();
    xml(&apps)
}

fn launch(host: &Host, req: &Req, device: &str, name: &str, (local, peer): (Option<SocketAddr>, Option<SocketAddr>), resume: bool) -> Resp {
    let path = if resume { "/resume" } else { "/launch" };
    let (Some(key), Some(keyid)) = (req.get("rikey").and_then(crate::ident::unhex), req.get("rikeyid")) else {
        return xml_err(400, path, "Missing rikey or rikeyid");
    };
    let Ok(key) = <[u8; 16]>::try_from(key.as_slice()) else { return xml_err(400, path, "bad rikey") };
    let Ok(keyid) = keyid.parse::<i64>() else { return xml_err(400, path, "bad rikeyid") };
    let app = req.get("appid").and_then(|a| a.parse::<u32>().ok()).or_else(|| host.running_app(device)).unwrap_or(0);
    if !host.apps().iter().any(|(id, _)| *id == app) {
        return xml_err(404, path, "No such app");
    }
    let mode = req.get("mode").and_then(parse_mode);
    let mut ping = [0u8; 8];
    let mut cd = [0u8; 4];
    openssl::rand::rand_bytes(&mut ping).expect("random");
    openssl::rand::rand_bytes(&mut cd).expect("random");
    let l = Launch {
        device: device.to_string(),
        device_name: name.to_string(),
        app,
        key,
        key_id: keyid as i32 as u32,
        ping: hex(&ping),
        connect_data: u32::from_le_bytes(cd),
        mode,
        ip: peer.map(|p| p.ip().to_canonical()),
    };
    host.launch(l);
    let addr = match local {
        Some(SocketAddr::V6(a)) if a.ip().to_ipv4_mapped().is_none() => format!("[{}]", a.ip()),
        Some(SocketAddr::V6(a)) => a.ip().to_ipv4_mapped().unwrap().to_string(),
        Some(a) => a.ip().to_string(),
        None => "127.0.0.1".into(),
    };
    let tail = if resume { "<resume>1</resume>" } else { "<gamesession>1</gamesession>" };
    xml(&format!("<sessionUrl0>rtsp://{addr}:{}</sessionUrl0>{tail}", crate::rtsp::PORT))
}

/// "1920x1080x60" → (1920, 1080, 60).
pub fn parse_mode(s: &str) -> Option<(u32, u32, u32)> {
    let mut it = s.split('x').map(|p| p.parse::<u32>().ok());
    Some((it.next()??, it.next()??, it.next()??))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_targets_and_modes() {
        let r = parse_target("/pair?uniqueid=0123456789ABCDEF&devicename=Pixel%20Tab&phrase=getservercert");
        assert_eq!(r.path, "/pair");
        assert_eq!(r.get("devicename"), Some("Pixel Tab"));
        assert_eq!(r.get("phrase"), Some("getservercert"));
        assert_eq!(r.get("nope"), None);
        assert_eq!(parse_mode("1920x1080x60"), Some((1920, 1080, 60)));
        assert_eq!(parse_mode("1920x1080"), None);
        assert_eq!(esc("a<b&\"c\""), "a&lt;b&amp;&quot;c&quot;");
        assert_eq!(unescape("100%"), "100%");
    }
}
