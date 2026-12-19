//! Native Messaging host of luneo's browser extension (B-199 step 4): Chrome starts `luneo` with
//! the extension's origin as its first argument and talks over stdin/stdout (JSON, each message
//! led by its length as a native-endian u32). luneo relays: messages from the extension go to
//! luneod as `browser.event` requests, luneod's `browser.cmd` events go to the extension. When
//! either side goes away luneo ends; the extension connects again (and Chrome starts a new host).

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::UnixStream;
use std::process::ExitCode;

use serde_json::{Value as Json, json};

/// Chrome refuses larger messages to the extension.
const MAX_OUT: usize = 1 << 20;

fn read_msg(r: &mut impl Read) -> Option<Json> {
    let mut len = [0u8; 4];
    r.read_exact(&mut len).ok()?;
    let n = u32::from_ne_bytes(len) as usize;
    if n > 64 << 20 {
        return None;
    }
    let mut buf = vec![0u8; n];
    r.read_exact(&mut buf).ok()?;
    serde_json::from_slice(&buf).ok()
}

fn write_msg(w: &mut impl Write, v: &Json) -> bool {
    let Ok(b) = serde_json::to_vec(v) else { return true };
    if b.len() > MAX_OUT {
        return true;
    }
    w.write_all(&(b.len() as u32).to_ne_bytes()).is_ok() && w.write_all(&b).is_ok() && w.flush().is_ok()
}

pub fn run(origin: &str) -> ExitCode {
    let Ok(path) = luneo_proto::socket_path() else { return ExitCode::FAILURE };
    let Ok(mut sock) = UnixStream::connect(&path) else {
        eprintln!("luneo browser host: luneod not reachable at {}", path.display());
        return ExitCode::FAILURE;
    };
    let Ok(reader) = sock.try_clone() else { return ExitCode::FAILURE };
    let line = |id: u64, method: &str, params: Json| {
        let mut l = serde_json::to_vec(&json!({ "id": id, "method": method, "params": params })).unwrap_or_default();
        l.push(b'\n');
        l
    };
    let sub = line(1, luneo_proto::method::SUBSCRIBE, json!({ "events": ["browser.cmd"] }));
    if sock.write_all(&sub).is_err() {
        return ExitCode::FAILURE;
    }
    // luneod → extension.
    std::thread::spawn(move || {
        let mut out = std::io::stdout().lock();
        for l in BufReader::new(reader).lines() {
            let Ok(l) = l else { break };
            let Ok(v) = serde_json::from_str::<Json>(&l) else { continue };
            if v["event"] == "browser.cmd" && !write_msg(&mut out, &v["data"]) {
                break;
            }
        }
        std::process::exit(0);
    });
    // Extension → luneod.
    let mut input = std::io::stdin().lock();
    let mut id = 2;
    while let Some(mut msg) = read_msg(&mut input) {
        if let Some(o) = msg.as_object_mut() {
            o.insert("origin".into(), json!(origin));
        }
        let l = line(id, luneo_proto::method::BROWSER_EVENT, msg);
        // luneod drops a connection whose line is too long: one oversized message is lost instead.
        if l.len() > luneo_proto::MAX_LINE {
            eprintln!("luneo browser host: a message of {} bytes is too long for luneod, dropped", l.len());
            continue;
        }
        if sock.write_all(&l).is_err() {
            break;
        }
        id += 1;
    }
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    #[test]
    fn messages_round_trip() {
        let mut buf = Vec::new();
        assert!(super::write_msg(&mut buf, &serde_json::json!({ "cmd": "sync" })));
        let v = super::read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(v["cmd"], "sync");
    }
}
