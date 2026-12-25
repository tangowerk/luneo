//! RTSP handshake on TCP 48010 (notes/stream/protocol.md 3): OPTIONS, DESCRIBE, three SETUPs,
//! ANNOUNCE (the stream configuration) and PLAY, one request per connection, plaintext
//! (/launch answers `rtsp://`).

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use crate::host::{Host, Launch};

pub const PORT: u16 = 48010;
pub const VIDEO_PORT: u16 = 47998;
pub const CONTROL_PORT: u16 = 47999;
pub const AUDIO_PORT: u16 = 48000;
const SESSION: &str = "DEADBEEFCAFE";

/// What the device asked for in its ANNOUNCE.
#[derive(Clone, Debug, PartialEq)]
pub struct Config {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    /// Payload bytes per video packet (the datagram is 16 bytes more).
    pub packet_size: usize,
    pub bitrate_kbps: u32,
    /// 0 H.264, 1 HEVC.
    pub codec: u32,
    pub min_fec: u32,
    /// Opus frame length in ms.
    pub audio_ms: u32,
    pub channels: u32,
    pub audio_encrypted: bool,
    /// (colour space 0 601 / 1 709 / 2 2020, full range).
    pub csc: (u32, bool),
}

pub struct Request {
    pub method: String,
    pub target: String,
    pub headers: HashMap<String, String>,
    pub body: String,
}

/// Reads one plaintext RTSP request.
pub fn read_request(r: &mut impl Read) -> Option<Request> {
    let mut br = BufReader::new(r);
    let mut line = String::new();
    br.read_line(&mut line).ok()?;
    let mut it = line.split_whitespace();
    let (method, target) = (it.next()?.to_string(), it.next()?.to_string());
    let mut headers = HashMap::new();
    loop {
        let mut h = String::new();
        if br.read_line(&mut h).ok()? == 0 || h.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }
    let len = headers.get("content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    let mut body = vec![0; len.min(1 << 20)];
    br.read_exact(&mut body).ok()?;
    Some(Request { method, target, headers, body: String::from_utf8_lossy(&body).into_owned() })
}

fn respond(w: &mut impl Write, code: u16, cseq: &str, extra: &[(String, String)], body: &str) {
    let reason = match code {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        _ => "Error",
    };
    let mut s = format!("RTSP/1.0 {code} {reason}\r\nCSeq: {cseq}\r\n");
    for (k, v) in extra {
        s.push_str(&format!("{k}: {v}\r\n"));
    }
    s.push_str("\r\n");
    s.push_str(body);
    let _ = w.write_all(s.as_bytes());
    let _ = w.flush();
}

/// The DESCRIBE payload: codecs, encryption, audio layouts.
pub fn describe(hevc: bool) -> String {
    let mut s = String::new();
    // 0x01: pen/touch events (without it devices turn touch into mouse input). Controller
    // touchpads and motion (0x02) aren't handled.
    s.push_str("a=x-ss-general.featureFlags:1\n");
    s.push_str("a=x-ss-general.encryptionSupported:5\n");
    s.push_str("a=x-ss-general.encryptionRequested:1\n");
    if hevc {
        s.push_str("sprop-parameter-sets=AAAAAU\n");
    }
    for p in ["21101", "21101", "642012453", "660012345", "85301245673", "88001234567"] {
        s.push_str(&format!("a=fmtp:97 surround-params={p}\n"));
    }
    s
}

/// The ANNOUNCE's `a=name:value` attributes.
pub fn attributes(sdp: &str) -> HashMap<String, String> {
    sdp.lines()
        .filter_map(|l| l.strip_prefix("a="))
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_string(), v.trim_end().to_string()))
        .collect()
}

/// The stream configuration from ANNOUNCE attributes.
pub fn config(a: &HashMap<String, String>) -> Result<Config, String> {
    let num = |k: &str| -> Result<i64, String> {
        a.get(k).ok_or(format!("{k} missing"))?.trim().parse::<i64>().map_err(|_| format!("{k} not a number"))
    };
    let opt = |k: &str, d: i64| a.get(k).and_then(|v| v.trim().parse::<i64>().ok()).unwrap_or(d);
    let channels = num("x-nv-audio.surround.numChannels")? as u32;
    if channels != 2 {
        return Err(format!("{channels} audio channels (only stereo for now)"));
    }
    let max = num("x-nv-vqos[0].bw.maximumBitrateKbps")?;
    let configured = opt("x-ml-video.configuredBitrateKbps", 0);
    let bitrate = if configured > 0 {
        // Sunshine's share for video: FEC and audio taken off.
        let b = configured * 80 / 100;
        b - (b / 5).min(128) - (b / 10).min(500)
    } else {
        max
    };
    // The packetizer divides by it and sizes its buffers with it: only what fits a datagram.
    let packet_size = num("x-nv-video[0].packetSize")?;
    if !(128..=9000).contains(&packet_size) {
        return Err(format!("packet size {packet_size} out of range"));
    }
    let csc = opt("x-nv-video[0].encoderCscMode", 0);
    let flags = opt("x-nv-general.featureFlags", 0);
    let enc = opt("x-ss-general.encryptionEnabled", 0);
    Ok(Config {
        width: num("x-nv-video[0].clientViewportWd")? as u32,
        height: num("x-nv-video[0].clientViewportHt")? as u32,
        fps: num("x-nv-video[0].maxFPS")? as u32,
        packet_size: packet_size as usize,
        bitrate_kbps: bitrate.max(500) as u32,
        codec: opt("x-nv-vqos[0].bitStreamFormat", 0) as u32,
        min_fec: num("x-nv-vqos[0].fec.minRequiredFecPackets")? as u32,
        audio_ms: num("x-nv-aqos.packetDuration")? as u32,
        channels,
        audio_encrypted: flags & 0x20 != 0 || enc & 0x04 != 0,
        csc: ((csc >> 1) as u32, csc & 1 != 0),
    })
}

pub fn serve(host: Arc<Host>, bind: IpAddr) -> Result<(), String> {
    let l = TcpListener::bind(SocketAddr::new(bind, PORT)).map_err(|e| format!("port {PORT}: {e}"))?;
    std::thread::Builder::new()
        .name("rtsp".into())
        .spawn(move || {
            for s in l.incoming().flatten() {
                if !s.peer_addr().is_ok_and(|a| crate::net::allowed(a.ip())) {
                    continue;
                }
                let h = host.clone();
                std::thread::spawn(move || conn(&h, s));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

/// The launch an RTSP connection belongs to: the one of its address, else the only waiting one.
fn launch_for(host: &Arc<Host>, peer: Option<IpAddr>) -> Option<Launch> {
    let l = host.launches.lock().unwrap();
    let by_ip: Vec<&Launch> = l.values().filter(|x| x.ip.is_some() && x.ip == peer).collect();
    if by_ip.len() == 1 {
        return Some(by_ip[0].clone());
    }
    (l.len() == 1).then(|| l.values().next().cloned()).flatten()
}

fn conn(host: &Arc<Host>, mut s: TcpStream) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let peer = s.peer_addr().ok().map(|a| a.ip().to_canonical());
    let Some(req) = read_request(&mut s) else { return };
    let cseq = req.headers.get("cseq").cloned().unwrap_or_else(|| "0".into());
    let Some(launch) = launch_for(host, peer) else {
        eprintln!("luneo-stream: RTSP {} from {peer:?} without a launch", req.method);
        respond(&mut s, 404, &cseq, &[], "");
        return;
    };
    let session = || ("Session".to_string(), format!("{SESSION};timeout = 90"));
    match req.method.as_str() {
        "OPTIONS" | "PLAY" => respond(&mut s, 200, &cseq, &[], ""),
        "DESCRIBE" => respond(&mut s, 200, &cseq, &[], &describe(host.hevc)),
        "SETUP" => {
            let kind = req.target.split_once('=').map(|(_, r)| r.split('/').next().unwrap_or("")).unwrap_or("");
            let port = match kind {
                "audio" => AUDIO_PORT,
                "video" => VIDEO_PORT,
                "control" => CONTROL_PORT,
                _ => return respond(&mut s, 404, &cseq, &[], ""),
            };
            let mut extra = vec![session(), ("Transport".into(), format!("server_port={port}"))];
            if kind == "control" {
                extra.push(("X-SS-Connect-Data".into(), launch.connect_data.to_string()));
            } else {
                extra.push(("X-SS-Ping-Payload".into(), launch.ping.clone()));
            }
            respond(&mut s, 200, &cseq, &extra, "");
        }
        "ANNOUNCE" => match config(&attributes(&req.body)) {
            Ok(cfg) => {
                eprintln!(
                    "luneo-stream: {} asks for {}x{}@{} codec {} {} kbit/s, packets {}",
                    launch.device_name, cfg.width, cfg.height, cfg.fps, cfg.codec, cfg.bitrate_kbps, cfg.packet_size
                );
                crate::session::start(host, launch, cfg);
                respond(&mut s, 200, &cseq, &[], "");
            }
            Err(e) => {
                eprintln!("luneo-stream: ANNOUNCE from {}: {e}", launch.device_name);
                respond(&mut s, 400, &cseq, &[], "");
            }
        },
        m => {
            eprintln!("luneo-stream: RTSP {m}?");
            respond(&mut s, 404, &cseq, &[], "");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_requests_and_announce() {
        let raw = "ANNOUNCE streamid=control/13/0 RTSP/1.0\r\nCSeq: 6\r\nContent-length: 30\r\n\r\na=x-nv-aqos.packetDuration:5 \n";
        let r = read_request(&mut raw.as_bytes()).unwrap();
        assert_eq!((r.method.as_str(), r.headers["cseq"].as_str()), ("ANNOUNCE", "6"));
        assert_eq!(attributes(&r.body)["x-nv-aqos.packetDuration"], "5");
        let sdp = "v=0\na=x-nv-video[0].clientViewportWd:1920 \na=x-nv-video[0].clientViewportHt:1080 \n\
                   a=x-nv-video[0].maxFPS:60 \na=x-nv-video[0].packetSize:1392 \na=x-nv-vqos[0].bw.maximumBitrateKbps:16000 \n\
                   a=x-ml-video.configuredBitrateKbps:20000 \na=x-nv-vqos[0].bitStreamFormat:1 \n\
                   a=x-nv-vqos[0].fec.minRequiredFecPackets:2 \na=x-nv-aqos.packetDuration:5 \n\
                   a=x-nv-audio.surround.numChannels:2 \na=x-nv-general.featureFlags:167 \na=x-nv-video[0].encoderCscMode:3 \n";
        let c = config(&attributes(sdp)).unwrap();
        assert_eq!((c.width, c.height, c.fps, c.packet_size, c.codec), (1920, 1080, 60, 1392, 1));
        // The packetizer divides by the size minus its header: 16 and huge values are refused.
        for bad in ["16", "0", "-5", "4000000000"] {
            assert!(config(&attributes(&sdp.replace("packetSize:1392", &format!("packetSize:{bad}")))).is_err(), "{bad}");
        }
        assert!(c.audio_encrypted);
        assert_eq!(c.csc, (1, true));
        assert_eq!(c.bitrate_kbps, 16000 - 128 - 500);
        assert!(config(&attributes("a=x-nv-audio.surround.numChannels:6\n")).is_err());
        assert!(describe(true).contains("sprop-parameter-sets=AAAAAU"));
    }
}
