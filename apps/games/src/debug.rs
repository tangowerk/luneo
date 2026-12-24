//! Steam's debug port: its window is a web page, and a program on this computer may run JavaScript in it (as Decky does).
//! Only for installing without Steam's dialog, which has no other way. Unofficial: everything here may fail after an
//! update of Steam, then its own dialog comes up. The port is bound to 127.0.0.1 and only open when we started Steam.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const PORT: u16 = 8080;

/// `[app.games] steam_install`: on unless switched off.
pub fn on() -> bool {
    crate::setting("steam_install")
}

fn connect(wait: Duration) -> Result<BufReader<TcpStream>, String> {
    let s = TcpStream::connect_timeout(&SocketAddr::from((Ipv4Addr::LOCALHOST, PORT)), Duration::from_secs(1)).map_err(|e| e.to_string())?;
    s.set_read_timeout(Some(wait)).map_err(|e| e.to_string())?;
    Ok(BufReader::new(s))
}

/// The page that has Steam's functions.
fn page() -> Result<String, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut s = connect(Duration::from_secs(3))?;
    s.get_mut().write_all(format!("GET /json HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nConnection: close\r\n\r\n").as_bytes()).map_err(io)?;
    let mut size = 0;
    loop {
        let mut l = String::new();
        if s.read_line(&mut l).map_err(io)? == 0 || l.trim().is_empty() {
            break;
        }
        if let Some((k, v)) = l.split_once(':').filter(|(k, _)| k.eq_ignore_ascii_case("content-length")) {
            size = v.trim().parse().map_err(|_| format!("{k}?"))?;
        }
    }
    let mut body = vec![0; size.min(4 << 20)];
    s.read_exact(&mut body).map_err(io)?;
    let l: Value = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    let url = l.as_array().into_iter().flatten().find(|p| p["title"] == "SharedJSContext").and_then(|p| p["webSocketDebuggerUrl"].as_str());
    // Something else may use the port.
    url.and_then(|u| u.split_once("//")?.1.split_once('/')).map(|u| format!("/{}", u.1)).ok_or_else(|| "Steam's interface isn't there".into())
}

/// A text message as a client sends it: masked, here with zeros.
fn frame(text: &str) -> Vec<u8> {
    let mut f = vec![0x81];
    match text.len() {
        n @ 0..126 => f.push(0x80 | n as u8),
        n @ 126..0x1_0000 => {
            f.push(0xfe);
            f.extend((n as u16).to_be_bytes());
        }
        n => {
            f.push(0xff);
            f.extend((n as u64).to_be_bytes());
        }
    }
    f.extend([0; 4]);
    f.extend(text.as_bytes());
    f
}

/// The next whole message.
fn message(s: &mut impl Read) -> Result<Vec<u8>, String> {
    let io = |e: std::io::Error| e.to_string();
    let mut out = Vec::new();
    loop {
        let mut h = [0u8; 2];
        s.read_exact(&mut h).map_err(io)?;
        let n = match h[1] & 0x7f {
            126 => {
                let mut b = [0; 2];
                s.read_exact(&mut b).map_err(io)?;
                u16::from_be_bytes(b).into()
            }
            127 => {
                let mut b = [0; 8];
                s.read_exact(&mut b).map_err(io)?;
                u64::from_be_bytes(b)
            }
            n => u64::from(n),
        };
        if n + out.len() as u64 > 16 << 20 {
            return Err("too much".into());
        }
        let mut part = vec![0; n as usize];
        s.read_exact(&mut part).map_err(io)?;
        match h[0] & 0x0f {
            8 => return Err("Steam closed the connection".into()),
            // Pings: the connection is over before one matters.
            9 | 10 => continue,
            _ => out.extend(part),
        }
        if h[0] & 0x80 != 0 {
            return Ok(out);
        }
    }
}

/// Runs JavaScript in Steam and returns its value.
fn eval(js: &str, wait: Duration) -> Result<Value, String> {
    let io = |e: std::io::Error| e.to_string();
    let path = page()?;
    let mut s = connect(wait)?;
    let hello = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{PORT}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: bHVuZW8tZ2FtZXMtMDAwMQ==\r\nSec-WebSocket-Version: 13\r\n\r\n");
    s.get_mut().write_all(hello.as_bytes()).map_err(io)?;
    let mut first = String::new();
    s.read_line(&mut first).map_err(io)?;
    if !first.contains(" 101 ") {
        return Err(format!("Steam answers {}", first.trim()));
    }
    loop {
        let mut l = String::new();
        if s.read_line(&mut l).map_err(io)? == 0 || l.trim().is_empty() {
            break;
        }
    }
    let ask = json!({"id": 1, "method": "Runtime.evaluate", "params": {"expression": js, "awaitPromise": true, "returnByValue": true}});
    s.get_mut().write_all(&frame(&ask.to_string())).map_err(io)?;
    loop {
        let m: Value = serde_json::from_slice(&message(&mut s)?).map_err(|e| e.to_string())?;
        if m["id"] == 1 {
            return match m["result"]["exceptionDetails"]["exception"]["description"].as_str() {
                Some(e) => Err(e.lines().next().unwrap_or_default().into()),
                None => Ok(m["result"]["result"]["value"].clone()),
            };
        }
    }
}

/// Waits until Steam's interface answers and somebody is logged in.
pub fn ready(wait: Duration) -> bool {
    let t = Instant::now();
    loop {
        if eval("!!(window.SteamClient&&SteamClient.Installs&&window.appStore&&appStore.allApps.length)", Duration::from_secs(3)).is_ok_and(|v| v == true) {
            return true;
        }
        if t.elapsed() > wait {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// What came of it.
#[derive(Debug, PartialEq)]
pub enum Asked {
    /// Steam loads it.
    Loads,
    /// Bytes needed and free.
    NoRoom(u64, u64),
    /// Steam wants to know something: a licence, a key.
    Dialog,
}

/// Goes through Steam's steps with its defaults. Its dialog would open for a moment although it is answered already:
/// Steam's page opens windows with `window.open`, which does nothing meanwhile. No icon on the desktop.
/// It returns only when windows open again: after "dialog" the caller has Steam show its own. `real`: two at once.
const INSTALL: &str = r#"(async()=>{const id=ID,I=SteamClient.Installs,open=window.open.real||window.open;let end;const done=new Promise(r=>end=r);
window.open=Object.assign(()=>null,{real:open});
const h=I.RegisterForShowInstallWizard(i=>{if(i.currentAppID&&i.currentAppID!=id)return;const s=i.eInstallState;
if(s==7){if(i.nDiskSpaceRequired>=i.nDiskSpaceAvailable){I.CancelInstall();end(["room",i.nDiskSpaceRequired,i.nDiskSpaceAvailable])}else{I.SetCreateShortcuts(false,true);I.ContinueInstall()}}
else if(s==14)end(["ok"]);else if([4,6,8,11,13,15,16].includes(s)){I.CancelInstall();end(["dialog",s,i.eAppError])}});
try{I.OpenInstallWizard([id],"0");return await Promise.race([done,new Promise(r=>setTimeout(()=>{I.CancelInstall();r(["dialog",-1])},20000))])}
finally{h.unregister();await new Promise(r=>setTimeout(r,700));window.open=open}})()"#;

pub fn install(id: u32) -> Result<Asked, String> {
    let v = eval(&INSTALL.replace("ID", &id.to_string()), Duration::from_secs(25))?;
    Ok(match v[0].as_str() {
        Some("ok") => Asked::Loads,
        Some("room") => Asked::NoRoom(v[1].as_u64().unwrap_or(0), v[2].as_u64().unwrap_or(0)),
        _ => Asked::Dialog,
    })
}

/// Whether the game gets Steam's own controller always, or as Steam's settings say.
pub fn input(id: u32, on: bool) -> Result<(), String> {
    // Steam writes its file a moment later.
    let js = format!("(async()=>{{SteamClient.Apps.SetThirdPartyControllerConfiguration({id},{});await new Promise(r=>setTimeout(r,1500))}})()", if on { 2 } else { 1 });
    eval(&js, Duration::from_secs(4)).map(|_| ())
}

/// Shows Steam's overlay over the game or takes it away; false: nobody hears it.
pub fn overlay(id: u32, on: bool) -> bool {
    // Its "Overlay" and "Hidden".
    let state = if on { 2 } else { 0 };
    eval(&format!("SteamClient.Overlay.SetOverlayState(\"{id}\",{state})"), Duration::from_secs(1)).is_ok()
}

/// Forgets a start that is still being prepared.
pub fn stop(id: u32) {
    let _ = eval(&format!("SteamClient.Apps.TerminateApp(\"{id}\",false)"), Duration::from_secs(2));
}

/// Stops loading a game and removes what is there of it. Paused first: Steam notes a stop in the game's file a moment
/// later, and when the game is removed already that brings the file back.
pub fn cancel(id: u32) -> Result<(), String> {
    let js = format!("(async()=>{{SteamClient.Downloads.PauseAppUpdate({id});await new Promise(r=>setTimeout(r,2500));SteamClient.Installs.OpenUninstallWizard([{id}],\"0\",true);await new Promise(r=>setTimeout(r,1500))}})()");
    eval(&js, Duration::from_secs(8)).map(|_| ())
}

/// What Steam loads now: the game, how much of it in percent, how many seconds are left (0: not known). Its files say it only now and then.
pub fn loading() -> Option<(u32, u8, u64)> {
    let js = "new Promise(r=>{const h=SteamClient.Downloads.RegisterForDownloadOverview(o=>{setTimeout(()=>h.unregister());r([o.update_appid,o.overall_percent_complete,o.overall_estimated_time_remaining_sec])});setTimeout(()=>r(null),1500)})";
    let v = eval(js, Duration::from_secs(3)).ok()?;
    Some((v[0].as_u64()? as u32, v[1].as_f64()?.clamp(0.0, 100.0) as u8, v[2].as_f64().map_or(0, |s| s.max(0.0) as u64)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames() {
        assert_eq!(frame("ab"), [0x81, 0x82, 0, 0, 0, 0, b'a', b'b']);
        assert_eq!(frame(&"x".repeat(300))[..4], [0x81, 0xfe, 1, 44]);
        // In two parts, with a ping between.
        let b = [&[0x01u8, 2, b'a', b'b'][..], &[0x89, 0], &[0x80, 1, b'c']].concat();
        assert_eq!(message(&mut &b[..]).unwrap(), b"abc");
        assert!(message(&mut &[0x88u8, 0][..]).is_err() && message(&mut &[0x81u8, 5, 1][..]).is_err());
    }
}
