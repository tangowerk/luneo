//! The control stream (notes/stream/protocol.md 6): ENet on UDP 47999, every message AES-GCM
//! with the session key. Brings IDR requests and input from the device, takes the end of the
//! stream (termination) to it.

use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};

use openssl::symm::{Cipher, Crypter, Mode};
use rusty_enet as enet;

use crate::host::Host;

const REQUEST_IDR: u16 = 0x0302;
const INPUT_DATA: u16 = 0x0206;
const TERMINATION: u16 = 0x0109;
const RUMBLE: u16 = 0x010b;
/// The server ended the stream (graceful).
pub const TERM_CLOSED: u32 = 0x8003_0023;

/// Asks the control thread to do something.
pub enum Ctl {
    /// End a device's stream with this code.
    Terminate(String, u32),
}

fn ctl_channel() -> &'static std::sync::Mutex<Option<Sender<Ctl>>> {
    static C: std::sync::OnceLock<std::sync::Mutex<Option<Sender<Ctl>>>> = std::sync::OnceLock::new();
    C.get_or_init(Default::default)
}

pub fn send(c: Ctl) {
    if let Some(tx) = ctl_channel().lock().unwrap().as_ref() {
        let _ = tx.send(c);
    }
}

fn iv(seq: u32, dir: u8) -> [u8; 12] {
    let mut iv = [0u8; 12];
    iv[..4].copy_from_slice(&seq.to_le_bytes());
    iv[10] = dir;
    iv[11] = b'C';
    iv
}

/// AES-128-GCM: (ciphertext, tag).
pub fn gcm_seal(key: &[u8; 16], iv: &[u8], plain: &[u8]) -> Result<(Vec<u8>, [u8; 16]), String> {
    let mut c = Crypter::new(Cipher::aes_128_gcm(), Mode::Encrypt, key, Some(iv)).map_err(|e| e.to_string())?;
    let mut out = vec![0; plain.len() + 16];
    let n = c.update(plain, &mut out).map_err(|e| e.to_string())?;
    let m = c.finalize(&mut out[n..]).map_err(|e| e.to_string())?;
    out.truncate(n + m);
    let mut tag = [0u8; 16];
    c.get_tag(&mut tag).map_err(|e| e.to_string())?;
    Ok((out, tag))
}

pub fn gcm_open(key: &[u8; 16], iv: &[u8], cipher: &[u8], tag: &[u8]) -> Result<Vec<u8>, String> {
    let mut c = Crypter::new(Cipher::aes_128_gcm(), Mode::Decrypt, key, Some(iv)).map_err(|e| e.to_string())?;
    c.set_tag(tag).map_err(|e| e.to_string())?;
    let mut out = vec![0; cipher.len() + 16];
    let n = c.update(cipher, &mut out).map_err(|e| e.to_string())?;
    let m = c.finalize(&mut out[n..]).map_err(|_| "control message doesn't decrypt".to_string())?;
    out.truncate(n + m);
    Ok(out)
}

/// A control message from the device: (type, payload).
pub fn open_message(key: &[u8; 16], data: &[u8]) -> Result<(u16, Vec<u8>), String> {
    if data.len() < 8 + 16 + 4 || u16::from_le_bytes([data[0], data[1]]) != 1 {
        return Err("not an encrypted control message".into());
    }
    let len = u16::from_le_bytes([data[2], data[3]]) as usize;
    if len + 4 > data.len() || len < 4 + 16 {
        return Err("bad control message length".into());
    }
    let seq = u32::from_le_bytes(data[4..8].try_into().unwrap());
    let tag = &data[8..24];
    let plain = gcm_open(key, &iv(seq, b'C'), &data[24..4 + len], tag)?;
    if plain.len() < 4 {
        return Err("short control message".into());
    }
    let ty = u16::from_le_bytes([plain[0], plain[1]]);
    let plen = (u16::from_le_bytes([plain[2], plain[3]]) as usize).min(plain.len() - 4);
    Ok((ty, plain[4..4 + plen].to_vec()))
}

/// A control message to the device.
pub fn seal_message(key: &[u8; 16], seq: u32, ty: u16, payload: &[u8]) -> Result<Vec<u8>, String> {
    let mut plain = Vec::with_capacity(4 + payload.len());
    plain.extend_from_slice(&ty.to_le_bytes());
    plain.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    plain.extend_from_slice(payload);
    let (c, tag) = gcm_seal(key, &iv(seq, b'H'), &plain)?;
    let mut out = Vec::with_capacity(24 + c.len());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&((4 + 16 + c.len()) as u16).to_le_bytes());
    out.extend_from_slice(&seq.to_le_bytes());
    out.extend_from_slice(&tag);
    out.extend_from_slice(&c);
    Ok(out)
}

struct Conn {
    peer: enet::PeerID,
    device: String,
    name: String,
    key: [u8; 16],
    seq: u32,
}

/// Starts the control thread on `bind`.
pub fn serve(host: Arc<Host>, bind: IpAddr) -> Result<(), String> {
    let sock = UdpSocket::bind(SocketAddr::new(bind, crate::rtsp::CONTROL_PORT)).map_err(|e| format!("port {}: {e}", crate::rtsp::CONTROL_PORT))?;
    let fd = sock.as_raw_fd();
    let settings = enet::HostSettings { peer_limit: 16, channel_limit: 255, ..Default::default() };
    let mut eh = enet::Host::new(sock, settings).map_err(|e| format!("ENet: {e:?}"))?;
    let (tx, rx): (Sender<Ctl>, Receiver<Ctl>) = channel();
    *ctl_channel().lock().unwrap() = Some(tx);
    std::thread::Builder::new()
        .name("control".into())
        .spawn(move || {
            let mut conns: Vec<Conn> = Vec::new();
            let mut pads = crate::pad::Pads::default();
            // ENet works by the clock (resends, timeouts) while somebody is there or was just now; else a packet wakes it.
            let mut busy = std::time::Instant::now();
            loop {
                let mut fds: Vec<libc::pollfd> = std::iter::once(fd).chain(pads.fds()).map(|fd| libc::pollfd { fd, events: libc::POLLIN, revents: 0 }).collect();
                let wait = if conns.is_empty() && busy.elapsed().as_secs() >= 20 { -1 } else { 10 };
                // SAFETY: valid pollfds.
                if unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, wait) } > 0 || !conns.is_empty() {
                    busy = std::time::Instant::now();
                }
                for (device, payload) in pads.poll() {
                    let Some(c) = conns.iter_mut().find(|c| c.device == device) else { continue };
                    if let Ok(m) = seal_message(&c.key, c.seq, RUMBLE, &payload) {
                        c.seq += 1;
                        let _ = eh.peer_mut(c.peer).send(0, &enet::Packet::reliable(m.as_slice()));
                    }
                }
                while let Ok(c) = rx.try_recv() {
                    match c {
                        Ctl::Terminate(device, code) => {
                            pads.drop_device(&device);
                            if let Some(i) = conns.iter().position(|c| c.device == device) {
                                let mut c = conns.remove(i);
                                if let Ok(m) = seal_message(&c.key, c.seq, TERMINATION, &code.to_be_bytes()) {
                                    c.seq += 1;
                                    let _ = eh.peer_mut(c.peer).send(0, &enet::Packet::reliable(m.as_slice()));
                                }
                                eh.flush();
                                eh.peer_mut(c.peer).disconnect_later(0);
                            }
                        }
                    }
                }
                loop {
                    let ev = match eh.service() {
                        Ok(Some(e)) => e.no_ref(),
                        Ok(None) => break,
                        Err(e) => {
                            eprintln!("luneo-stream: control: {e}");
                            break;
                        }
                    };
                    match ev {
                        enet::EventNoRef::Connect { peer, data } => {
                            match crate::session::by_connect_data(data) {
                                Some((device, name, key)) => {
                                    eh.peer_mut(peer).set_timeout(0, 10_000, 15_000);
                                    conns.retain(|c| c.device != device);
                                    eprintln!("luneo-stream: control connected for {device}");
                                    conns.push(Conn { peer, device, name, key, seq: 0 });
                                }
                                None => {
                                    eprintln!("luneo-stream: control connect with unknown data {data}");
                                    eh.peer_mut(peer).disconnect_now(0);
                                }
                            }
                        }
                        enet::EventNoRef::Disconnect { peer, .. } => {
                            if let Some(i) = conns.iter().position(|c| c.peer == peer) {
                                let c = conns.remove(i);
                                pads.drop_device(&c.device);
                                eprintln!("luneo-stream: control gone for {}", c.device);
                                host.cancel(&c.device);
                            }
                        }
                        enet::EventNoRef::Receive { peer, packet, .. } => {
                            let Some(c) = conns.iter().find(|c| c.peer == peer) else { continue };
                            match open_message(&c.key, packet.data()) {
                                Ok((REQUEST_IDR, _)) => crate::session::request_idr(&c.device),
                                Ok((INPUT_DATA, p)) => {
                                    let mut warn = |e: String| {
                                        eprintln!("luneo-stream: no gamepads: {e}");
                                        let need = "luneo needs /dev/uinput (package steam-devices or game-devices-udev).";
                                        host.toast("Gamepads from Moonlight don't work", &format!("{need} {e}"));
                                    };
                                    if !pads.packet(&c.device, &c.name, &p, &mut warn) {
                                        crate::input::packet(&host, &c.device, &p);
                                    }
                                }
                                Ok((t, p)) if std::env::var_os("LUNEO_STREAM_DEBUG").is_some() => {
                                    eprintln!("luneo-stream: control type {t:#06x}, {} bytes", p.len())
                                }
                                Ok(_) => {}
                                Err(e) => eprintln!("luneo-stream: control from {}: {e}", c.device),
                            }
                        }
                    }
                }
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_round_trip() {
        let key = [7u8; 16];
        let m = seal_message(&key, 3, REQUEST_IDR, &[0, 0]).unwrap();
        // What the device sends looks the same with 'C' as direction.
        let mut plain = REQUEST_IDR.to_le_bytes().to_vec();
        plain.extend_from_slice(&2u16.to_le_bytes());
        plain.extend_from_slice(&[0, 0]);
        let (c, tag) = gcm_seal(&key, &iv(5, b'C'), &plain).unwrap();
        let mut d = 1u16.to_le_bytes().to_vec();
        d.extend_from_slice(&((20 + c.len()) as u16).to_le_bytes());
        d.extend_from_slice(&5u32.to_le_bytes());
        d.extend_from_slice(&tag);
        d.extend_from_slice(&c);
        assert_eq!(open_message(&key, &d).unwrap(), (REQUEST_IDR, vec![0, 0]));
        // Ours uses 'H': the device's direction doesn't open it.
        assert!(open_message(&key, &m).is_err());
        assert_eq!(m.len(), 24 + 6);
    }
}
