//! Input packets from the device (notes/stream/protocol.md 7), turned into JSON lines for
//! luneod, which feeds them to luneo-wm on the device's display:
//! `{"event":"input","device":ID,"kind":"key","code":EVDEV,"down":B}`, `"rel"` (dx, dy),
//! `"abs"` (x, y as fractions of the picture), `"button"` (button: 1 left 2 middle 3 right
//! 4 back 5 forward, down), `"scroll"` (dy, dx in 1/120 notches, down/right positive), `"text"`,
//! `"touch"` (touch: 0 down 1 motion 2 up 3 cancel-all, id, x, y as fractions; a pen is one
//! more finger, id [`PEN_ID`]).

use serde_json::{Value, json};

use crate::host::Host;

/// Windows virtual-key code → Linux evdev key code (US positions), as far as keyboards have them.
pub fn vk_to_evdev(vk: u8) -> Option<u16> {
    Some(match vk {
        0x08 => 14,  // backspace
        0x09 => 15,  // tab
        0x0C => 76,  // clear (keypad 5)
        0x0D => 28,  // enter
        0x10 | 0xA0 => 42, // shift
        0x11 | 0xA2 => 29, // ctrl
        0x12 | 0xA4 => 56, // alt
        0x13 => 119, // pause
        0x14 => 58,  // caps lock
        0x1B => 1,   // escape
        0x20 => 57,  // space
        0x21 => 104, // page up
        0x22 => 109, // page down
        0x23 => 107, // end
        0x24 => 102, // home
        0x25 => 105, // left
        0x26 => 103, // up
        0x27 => 106, // right
        0x28 => 108, // down
        0x2C => 99,  // print screen
        0x2D => 110, // insert
        0x2E => 111, // delete
        0x30 => 11,
        0x31..=0x39 => 2 + (vk - 0x31) as u16,
        0x41..=0x5A => [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44][(vk - 0x41) as usize],
        0x5B => 125, // left meta
        0x5C => 126, // right meta
        0x5D => 127, // menu
        0x60 => 82,
        0x61 => 79,
        0x62 => 80,
        0x63 => 81,
        0x64 => 75,
        0x65 => 76,
        0x66 => 77,
        0x67 => 71,
        0x68 => 72,
        0x69 => 73,
        0x6A => 55,  // keypad *
        0x6B => 78,  // keypad +
        0x6D => 74,  // keypad -
        0x6E => 83,  // keypad .
        0x6F => 98,  // keypad /
        0x70..=0x7B => [59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 87, 88][(vk - 0x70) as usize],
        0x7C..=0x87 => 183 + (vk - 0x7C) as u16, // F13–F24
        0x90 => 69,  // num lock
        0x91 => 70,  // scroll lock
        0xA1 => 54,  // right shift
        0xA3 => 97,  // right ctrl
        0xA5 => 100, // right alt (AltGr)
        0xAD => 113, // mute
        0xAE => 114, // volume down
        0xAF => 115, // volume up
        0xB0 => 163, // next track
        0xB1 => 165, // previous track
        0xB2 => 166, // stop
        0xB3 => 164, // play/pause
        0xBA => 39,  // ;
        0xBB => 13,  // =
        0xBC => 51,  // ,
        0xBD => 12,  // -
        0xBE => 52,  // .
        0xBF => 53,  // /
        0xC0 => 41,  // `
        0xDB => 26,  // [
        0xDC => 43,  // backslash
        0xDD => 27,  // ]
        0xDE => 40,  // '
        0xE2 => 86,  // the key between left shift and Z (ISO)
        _ => return None,
    })
}

/// The id a pen's point gets (fingers keep the device's ids).
pub const PEN_ID: u32 = 0xFFFF_0000;

fn lef32(p: &[u8], at: usize) -> Option<f64> {
    Some(f32::from_le_bytes(p.get(at..at + 4)?.try_into().ok()?) as f64)
}

/// Moonlight's touch event type → network_touch kind (hover and button-only events: None; a
/// single cancelled point ends like a lift).
fn touch_kind(t: u8) -> Option<u32> {
    Some(match t {
        1 => 0,
        3 => 1,
        2 | 4 => 2,
        7 => 3,
        _ => return None,
    })
}

fn touch(kind: u8, id: u32, x: f64, y: f64) -> Option<Value> {
    if !(x.is_finite() && y.is_finite()) {
        return None;
    }
    Some(json!({"kind": "touch", "touch": touch_kind(kind)?, "id": id, "x": x.clamp(0.0, 1.0), "y": y.clamp(0.0, 1.0)}))
}

fn be16(p: &[u8], at: usize) -> Option<i16> {
    Some(i16::from_be_bytes([*p.get(at)?, *p.get(at + 1)?]))
}

/// One input packet as an event for luneod (None: not for luneod, or malformed).
pub fn decode(p: &[u8]) -> Option<Value> {
    if p.len() < 8 {
        return None;
    }
    let size = u32::from_be_bytes(p[0..4].try_into().ok()?) as usize;
    let magic = u32::from_le_bytes(p[4..8].try_into().ok()?);
    let b = &p[8..(4 + size).min(p.len()).max(8)];
    Some(match magic {
        0x03 | 0x04 => {
            let code = u16::from_le_bytes([*b.get(1)?, *b.get(2)?]);
            json!({"kind": "key", "code": vk_to_evdev(code as u8)?, "down": magic == 0x03})
        }
        0x17 => json!({"kind": "text", "text": String::from_utf8_lossy(b)}),
        0x07 => json!({"kind": "rel", "dx": be16(b, 0)?, "dy": be16(b, 2)?}),
        0x05 => {
            let (x, y) = (be16(b, 0)? as f64, be16(b, 2)? as f64);
            let (w, h) = (be16(b, 6)? as f64 + 1.0, be16(b, 8)? as f64 + 1.0);
            if w <= 0.0 || h <= 0.0 {
                return None;
            }
            json!({"kind": "abs", "x": (x / w).clamp(0.0, 1.0), "y": (y / h).clamp(0.0, 1.0)})
        }
        0x08 | 0x09 => json!({"kind": "button", "button": *b.first()?, "down": magic == 0x08}),
        // Windows: positive is away from the user (up); luneo: positive scrolls down.
        0x0A => json!({"kind": "scroll", "dy": -(be16(b, 0)? as i32), "dx": 0}),
        0x5500_0001 => json!({"kind": "scroll", "dy": 0, "dx": be16(b, 0)? as i32}),
        0x5500_0002 => touch(*b.first()?, u32::from_le_bytes(b.get(4..8)?.try_into().ok()?), lef32(b, 8)?, lef32(b, 12)?)?,
        0x5500_0003 => touch(*b.first()?, PEN_ID, lef32(b, 4)?, lef32(b, 8)?)?,
        _ => return None,
    })
}

/// An INPUT_DATA payload from `device`'s control stream.
pub fn packet(host: &Host, device: &str, p: &[u8]) {
    if std::env::var_os("LUNEO_STREAM_DEBUG").is_some() {
        let head: Vec<String> = p.iter().take(16).map(|b| format!("{b:02x}")).collect();
        eprintln!("luneo-stream: input {} bytes: {}", p.len(), head.join(" "));
    }
    if let Some(mut v) = decode(p) {
        v["event"] = json!("input");
        v["device"] = json!(device);
        host.emit(v);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pkt(magic: u32, body: &[u8]) -> Vec<u8> {
        let mut v = ((body.len() + 4) as u32).to_be_bytes().to_vec();
        v.extend_from_slice(&magic.to_le_bytes());
        v.extend_from_slice(body);
        v
    }

    #[test]
    fn decodes_packets() {
        // Key A down: flags, LE16 0x8041, modifiers, zero.
        assert_eq!(decode(&pkt(3, &[0, 0x41, 0x80, 0, 0, 0])).unwrap(), json!({"kind": "key", "code": 30, "down": true}));
        assert_eq!(decode(&pkt(7, &[0xff, 0xfe, 0, 3])).unwrap(), json!({"kind": "rel", "dx": -2, "dy": 3}));
        let abs = decode(&pkt(5, &[0, 100, 0, 50, 0, 0, 0, 199, 0, 99])).unwrap();
        assert_eq!((abs["x"].as_f64().unwrap(), abs["y"].as_f64().unwrap()), (0.5, 0.5));
        assert_eq!(decode(&pkt(8, &[3])).unwrap(), json!({"kind": "button", "button": 3, "down": true}));
        assert_eq!(decode(&pkt(0x0A, &[0, 120, 0, 120, 0, 0])).unwrap()["dy"], -120);
        assert_eq!(decode(&pkt(0x17, "hé".as_bytes())).unwrap()["text"], "hé");
        assert!(decode(&pkt(0x0C, &[0; 20])).is_none());
        // Finger 7 down at (0.25, 0.75); hover is nothing; a pen moves as its own point.
        let mut t = vec![1, 0, 0xff, 0xff, 7, 0, 0, 0];
        t.extend_from_slice(&0.25f32.to_le_bytes());
        t.extend_from_slice(&0.75f32.to_le_bytes());
        t.extend_from_slice(&[0; 12]);
        assert_eq!(decode(&pkt(0x5500_0002, &t)).unwrap(), json!({"kind": "touch", "touch": 0, "id": 7, "x": 0.25, "y": 0.75}));
        t[0] = 0;
        assert!(decode(&pkt(0x5500_0002, &t)).is_none());
        let mut pen = vec![3, 1, 0, 0];
        pen.extend_from_slice(&0.5f32.to_le_bytes());
        pen.extend_from_slice(&1.5f32.to_le_bytes());
        assert_eq!(decode(&pkt(0x5500_0003, &pen)).unwrap(), json!({"kind": "touch", "touch": 1, "id": PEN_ID, "x": 0.5, "y": 1.0}));
        assert_eq!(vk_to_evdev(0x5A), Some(44));
        assert_eq!(vk_to_evdev(0x7B), Some(88));
    }
}
