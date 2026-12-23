//! Gamepads from the device (notes/stream/protocol.md 7): every controller the device reports
//! becomes a virtual Xbox 360 pad through /dev/uinput (games and Steam know it without a
//! mapping). Rumble the game asks for goes back to the device. Lives on the control thread.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

const MULTI_CONTROLLER: u32 = 0x0C;
const ARRIVAL: u32 = 0x5500_0004;
/// Controller touchpad, motion, battery: not advertised (featureFlags 0x01 only), ignored.
const IGNORED: [u32; 3] = [0x5500_0005, 0x5500_0006, 0x5500_0007];

const EV_SYN: u16 = 0;
const EV_KEY: u16 = 1;
const EV_ABS: u16 = 3;
const EV_FF: u16 = 0x15;
const EV_UINPUT: u16 = 0x0101;
const FF_RUMBLE: u16 = 0x50;
const UI_FF_UPLOAD: u16 = 1;
const UI_FF_ERASE: u16 = 2;
const ABS_X: u16 = 0;
const ABS_Y: u16 = 1;
const ABS_Z: u16 = 2;
const ABS_RX: u16 = 3;
const ABS_RY: u16 = 4;
const ABS_RZ: u16 = 5;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

/// Moonlight button flag → evdev key (xpad's Xbox 360 layout).
const BUTTONS: [(u32, u16); 11] = [
    (0x1000, 0x130),  // A → BTN_SOUTH
    (0x2000, 0x131),  // B → BTN_EAST
    (0x4000, 0x133),  // X → BTN_NORTH (xpad: BTN_X)
    (0x8000, 0x134),  // Y → BTN_WEST (xpad: BTN_Y)
    (0x100, 0x136),   // LB → BTN_TL
    (0x200, 0x137),   // RB → BTN_TR
    (0x20, 0x13a),    // BACK → BTN_SELECT
    (0x10, 0x13b),    // START → BTN_START
    (0x400, 0x13c),   // GUIDE → BTN_MODE
    (0x40, 0x13d),    // LS → BTN_THUMBL
    (0x80, 0x13e),    // RS → BTN_THUMBR
];
const DPAD: (u32, u32, u32, u32) = (0x1, 0x2, 0x4, 0x8);

// ioctl numbers (x86_64/aarch64 _IOC layout): dir << 30 | size << 16 | 'U' << 8 | nr.
const fn ioc(dir: u64, nr: u64, size: u64) -> u64 {
    (dir << 30) | (size << 16) | ((b'U' as u64) << 8) | nr
}
const UI_DEV_CREATE: u64 = ioc(0, 1, 0);
const UI_DEV_SETUP: u64 = ioc(1, 3, 92);
const UI_ABS_SETUP: u64 = ioc(1, 4, 28);
const UI_SET_EVBIT: u64 = ioc(1, 100, 4);
const UI_SET_KEYBIT: u64 = ioc(1, 101, 4);
const UI_SET_ABSBIT: u64 = ioc(1, 103, 4);
const UI_SET_FFBIT: u64 = ioc(1, 107, 4);
const UI_BEGIN_FF_UPLOAD: u64 = ioc(3, 200, 104);
const UI_END_FF_UPLOAD: u64 = ioc(1, 201, 104);
const UI_BEGIN_FF_ERASE: u64 = ioc(3, 202, 12);
const UI_END_FF_ERASE: u64 = ioc(1, 203, 12);

/// struct uinput_ff_upload: request_id, retval, then two struct ff_effect (48 bytes each, the
/// rumble magnitudes at 16/18 of an effect).
#[repr(C, align(8))]
struct FfUpload {
    request_id: u32,
    retval: i32,
    effect: [u8; 48],
    old: [u8; 48],
}

#[repr(C)]
struct FfErase {
    request_id: u32,
    retval: i32,
    effect_id: u32,
}

/// One virtual pad.
struct Pad {
    file: File,
    buttons: u32,
    /// Rumble effects the game uploaded: id → (strong, weak).
    effects: HashMap<i16, (u16, u16)>,
    /// What the device was last told: (low, high).
    rumble: (u16, u16),
}

/// Rumble for the device: (device, payload of a RUMBLE message).
pub type Rumble = (String, Vec<u8>);

#[derive(Default)]
pub struct Pads {
    pads: HashMap<(String, u16), Pad>,
    /// Reported once per host run: uinput isn't open to us.
    warned: bool,
}

fn ioctl_int(f: &File, req: u64, v: libc::c_int) -> std::io::Result<()> {
    // SAFETY: the uinput ioctls named here take an int by value.
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, v) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn ioctl_ptr<T>(f: &File, req: u64, v: &mut T) -> std::io::Result<()> {
    // SAFETY: `v` is the struct the request expects (sizes in the request numbers above).
    if unsafe { libc::ioctl(f.as_raw_fd(), req as _, v as *mut T) } < 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

fn event(ty: u16, code: u16, value: i32) -> [u8; 24] {
    let mut e = [0u8; 24];
    e[16..18].copy_from_slice(&ty.to_ne_bytes());
    e[18..20].copy_from_slice(&code.to_ne_bytes());
    e[20..24].copy_from_slice(&value.to_ne_bytes());
    e
}

fn create(name: &str) -> std::io::Result<File> {
    let f = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NONBLOCK).open("/dev/uinput")?;
    for ev in [EV_KEY, EV_ABS, EV_FF] {
        ioctl_int(&f, UI_SET_EVBIT, ev as _)?;
    }
    for (_, k) in BUTTONS {
        ioctl_int(&f, UI_SET_KEYBIT, k as _)?;
    }
    ioctl_int(&f, UI_SET_FFBIT, FF_RUMBLE as _)?;
    let axes = [
        (ABS_X, -32768, 32767, 16, 128),
        (ABS_Y, -32768, 32767, 16, 128),
        (ABS_RX, -32768, 32767, 16, 128),
        (ABS_RY, -32768, 32767, 16, 128),
        (ABS_Z, 0, 255, 0, 0),
        (ABS_RZ, 0, 255, 0, 0),
        (ABS_HAT0X, -1, 1, 0, 0),
        (ABS_HAT0Y, -1, 1, 0, 0),
    ];
    for (code, min, max, fuzz, flat) in axes {
        ioctl_int(&f, UI_SET_ABSBIT, code as _)?;
        // struct uinput_abs_setup: u16 code, u16 pad, struct input_absinfo (value, min, max, fuzz, flat, res).
        let mut s = [0u8; 28];
        s[0..2].copy_from_slice(&code.to_ne_bytes());
        for (i, v) in [0i32, min, max, fuzz, flat, 0].iter().enumerate() {
            s[4 + i * 4..8 + i * 4].copy_from_slice(&v.to_ne_bytes());
        }
        ioctl_ptr(&f, UI_ABS_SETUP, &mut s)?;
    }
    // struct uinput_setup: input_id (bustype, vendor, product, version), name[80], ff_effects_max.
    let mut s = [0u8; 92];
    for (i, v) in [0x03u16 /* BUS_USB */, 0x045e, 0x028e, 0x0110].iter().enumerate() {
        s[i * 2..i * 2 + 2].copy_from_slice(&v.to_ne_bytes());
    }
    let n = name.as_bytes();
    let n = &n[..n.len().min(79)];
    s[8..8 + n.len()].copy_from_slice(n);
    s[88..92].copy_from_slice(&16u32.to_ne_bytes());
    ioctl_ptr(&f, UI_DEV_SETUP, &mut s)?;
    ioctl_int(&f, UI_DEV_CREATE, 0)?;
    Ok(f)
}

fn le16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

/// A multi-controller state packet: (controller, active mask, buttons, LT, RT, LX, LY, RX, RY).
type State = (u16, u16, u32, u8, u8, i16, i16, i16, i16);

fn parse_state(b: &[u8]) -> Option<State> {
    let buttons = le16(b, 8)? as u32 | (le16(b, 24)? as u32) << 16;
    let ax = |at| le16(b, at).map(|v| v as i16);
    Some((le16(b, 2)?, le16(b, 4)?, buttons, *b.get(10)?, *b.get(11)?, ax(12)?, ax(14)?, ax(16)?, ax(18)?))
}

/// The events for one state (Moonlight's sticks count up as positive, evdev's down).
fn state_events(old: u32, s: &State) -> Vec<[u8; 24]> {
    let &(_, _, buttons, lt, rt, lx, ly, rx, ry) = s;
    let mut v = Vec::new();
    for (flag, key) in BUTTONS {
        if (old ^ buttons) & flag != 0 {
            v.push(event(EV_KEY, key, (buttons & flag != 0) as i32));
        }
    }
    let on = |f: u32| (buttons & f != 0) as i32;
    v.push(event(EV_ABS, ABS_HAT0X, on(DPAD.3) - on(DPAD.2)));
    v.push(event(EV_ABS, ABS_HAT0Y, on(DPAD.1) - on(DPAD.0)));
    v.push(event(EV_ABS, ABS_Z, lt as i32));
    v.push(event(EV_ABS, ABS_RZ, rt as i32));
    v.push(event(EV_ABS, ABS_X, lx as i32));
    v.push(event(EV_ABS, ABS_Y, (-(ly as i32)).clamp(-32768, 32767)));
    v.push(event(EV_ABS, ABS_RX, rx as i32));
    v.push(event(EV_ABS, ABS_RY, (-(ry as i32)).clamp(-32768, 32767)));
    v.push(event(EV_SYN, 0, 0));
    v
}

impl Pads {
    /// Handles a gamepad packet (true: it was one, luneod doesn't see it). `name` labels the pad.
    pub fn packet(&mut self, device: &str, name: &str, p: &[u8], warn: &mut dyn FnMut(String)) -> bool {
        if p.len() < 8 {
            return false;
        }
        let magic = u32::from_le_bytes(p[4..8].try_into().unwrap());
        let b = &p[8..];
        match magic {
            MULTI_CONTROLLER => {
                let Some(s) = parse_state(b) else { return true };
                let (ctl, mask) = (s.0, s.1);
                // Controllers whose bit left the mask are gone.
                self.pads.retain(|(d, c), _| d != device || *c >= 16 || mask & (1 << c) != 0);
                if mask & (1 << (ctl & 15)) == 0 {
                    return true;
                }
                let key = (device.to_string(), ctl);
                if !self.pads.contains_key(&key) {
                    match create(&format!("{name} pad {} (luneo)", ctl + 1)) {
                        Ok(file) => {
                            eprintln!("luneo-stream: gamepad {} of {device} connected", ctl + 1);
                            self.pads.insert(key.clone(), Pad { file, buttons: 0, effects: HashMap::new(), rumble: (0, 0) });
                        }
                        Err(e) => {
                            if !self.warned {
                                self.warned = true;
                                warn(format!("/dev/uinput: {e}"));
                            }
                            return true;
                        }
                    }
                }
                let pad = self.pads.get_mut(&key).unwrap();
                let evs = state_events(pad.buttons, &s);
                pad.buttons = s.2;
                let buf: Vec<u8> = evs.concat();
                if let Err(e) = pad.file.write_all(&buf) {
                    eprintln!("luneo-stream: gamepad write: {e}");
                }
                true
            }
            ARRIVAL => true, // the first state packet creates the pad
            m if IGNORED.contains(&m) => true,
            _ => false,
        }
    }

    /// The device's stream ended: its pads go away like unplugged ones.
    pub fn drop_device(&mut self, device: &str) {
        self.pads.retain(|(d, _), _| d != device);
    }

    /// The pads' file descriptors (the control loop polls them for rumble).
    pub fn fds(&self) -> Vec<i32> {
        self.pads.values().map(|p| p.file.as_raw_fd()).collect()
    }

    /// Reads what games did with the pads (effect uploads, rumble on/off): rumble changes for
    /// the devices.
    pub fn poll(&mut self) -> Vec<Rumble> {
        let mut out = Vec::new();
        for ((device, ctl), pad) in self.pads.iter_mut() {
            let mut buf = [0u8; 24 * 16];
            loop {
                let n = match pad.file.read(&mut buf) {
                    Ok(n) if n >= 24 => n,
                    _ => break,
                };
                for e in buf[..n - n % 24].chunks_exact(24) {
                    let ty = u16::from_ne_bytes([e[16], e[17]]);
                    let code = u16::from_ne_bytes([e[18], e[19]]);
                    let value = i32::from_ne_bytes(e[20..24].try_into().unwrap());
                    match (ty, code) {
                        (EV_UINPUT, UI_FF_UPLOAD) => {
                            let mut up = FfUpload { request_id: value as u32, retval: 0, effect: [0; 48], old: [0; 48] };
                            if ioctl_ptr(&pad.file, UI_BEGIN_FF_UPLOAD, &mut up).is_ok() {
                                let id = i16::from_ne_bytes([up.effect[2], up.effect[3]]);
                                let kind = u16::from_ne_bytes([up.effect[0], up.effect[1]]);
                                if kind == FF_RUMBLE {
                                    let strong = u16::from_ne_bytes([up.effect[16], up.effect[17]]);
                                    let weak = u16::from_ne_bytes([up.effect[18], up.effect[19]]);
                                    pad.effects.insert(id, (strong, weak));
                                } else {
                                    up.retval = -libc::EINVAL;
                                }
                                let _ = ioctl_ptr(&pad.file, UI_END_FF_UPLOAD, &mut up);
                            }
                        }
                        (EV_UINPUT, UI_FF_ERASE) => {
                            let mut er = FfErase { request_id: value as u32, retval: 0, effect_id: 0 };
                            if ioctl_ptr(&pad.file, UI_BEGIN_FF_ERASE, &mut er).is_ok() {
                                pad.effects.remove(&(er.effect_id as i16));
                                let _ = ioctl_ptr(&pad.file, UI_END_FF_ERASE, &mut er);
                            }
                        }
                        (EV_FF, id) => {
                            let r = if value > 0 { pad.effects.get(&(id as i16)).copied().unwrap_or((0, 0)) } else { (0, 0) };
                            if r != pad.rumble {
                                pad.rumble = r;
                                out.push((device.clone(), rumble_payload(*ctl, r.0, r.1)));
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
        out
    }
}

/// RUMBLE (0x010b): LE32 0, LE16 controller, LE16 low frequency (strong), LE16 high (weak).
fn rumble_payload(ctl: u16, low: u16, high: u16) -> Vec<u8> {
    let mut v = vec![0u8; 4];
    v.extend_from_slice(&ctl.to_le_bytes());
    v.extend_from_slice(&low.to_le_bytes());
    v.extend_from_slice(&high.to_le_bytes());
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(e: &[u8; 24]) -> (u16, u16, i32) {
        (u16::from_ne_bytes([e[16], e[17]]), u16::from_ne_bytes([e[18], e[19]]), i32::from_ne_bytes(e[20..24].try_into().unwrap()))
    }

    #[test]
    fn state_to_events() {
        // Controller 0, mask 1, A + up held, LT 200, LX max, LY full up.
        let mut b = vec![0u8; 28];
        b[0..2].copy_from_slice(&0x1Au16.to_le_bytes());
        b[4..6].copy_from_slice(&1u16.to_le_bytes());
        b[8..10].copy_from_slice(&(0x1000u16 | 0x1).to_le_bytes());
        b[10] = 200;
        b[12..14].copy_from_slice(&32767i16.to_le_bytes());
        b[14..16].copy_from_slice(&32767i16.to_le_bytes());
        b[16..18].copy_from_slice(&(-32768i16).to_le_bytes());
        let s = parse_state(&b).unwrap();
        assert_eq!((s.0, s.1, s.2, s.3), (0, 1, 0x1001, 200));
        let evs: Vec<_> = state_events(0, &s).iter().map(ev).collect();
        assert!(evs.contains(&(EV_KEY, 0x130, 1)));
        assert!(evs.contains(&(EV_ABS, ABS_HAT0Y, -1)), "up is -1 on the hat");
        assert!(evs.contains(&(EV_ABS, ABS_Z, 200)));
        assert!(evs.contains(&(EV_ABS, ABS_X, 32767)));
        assert!(evs.contains(&(EV_ABS, ABS_Y, -32767)), "stick up is negative in evdev");
        assert!(evs.contains(&(EV_ABS, ABS_RX, -32768)));
        assert!(evs.contains(&(EV_ABS, ABS_RY, 0)));
        assert_eq!(evs.last(), Some(&(EV_SYN, 0, 0)));
        // A released: one key event, nothing for buttons that stayed.
        let s2 = (0, 1, 0x1, 0, 0, 0, 0, 0, 0);
        let keys: Vec<_> = state_events(0x1001, &s2).iter().map(ev).filter(|e| e.0 == EV_KEY).collect();
        assert_eq!(keys, vec![(EV_KEY, 0x130, 0)]);
    }

    #[test]
    fn rumble_message() {
        assert_eq!(rumble_payload(1, 0x1234, 0xff), vec![0, 0, 0, 0, 1, 0, 0x34, 0x12, 0xff, 0]);
        assert_eq!(std::mem::size_of::<FfUpload>(), 104);
        assert_eq!(std::mem::size_of::<FfErase>(), 12);
    }
}

#[cfg(test)]
mod uinput_tests {
    use super::*;

    /// Real /dev/uinput: a pad appears as a joystick, takes a state, gives rumble back.
    /// `cargo test --release -p luneo-stream -- --ignored pad_on_uinput`
    #[test]
    #[ignore]
    fn pad_on_uinput() {
        let mut pads = Pads::default();
        let mut state = vec![0u8; 8 + 28];
        state[0..4].copy_from_slice(&32u32.to_be_bytes());
        state[4..8].copy_from_slice(&MULTI_CONTROLLER.to_le_bytes());
        state[12..14].copy_from_slice(&1u16.to_le_bytes()); // mask: controller 0
        state[16..18].copy_from_slice(&0x1000u16.to_le_bytes()); // A
        assert!(pads.packet("dev", "Test", &state, &mut |e| panic!("{e}")));
        std::thread::sleep(std::time::Duration::from_millis(300));
        let node = std::fs::read_dir("/sys/class/input")
            .unwrap()
            .flatten()
            .find(|e| std::fs::read_to_string(e.path().join("device/name")).is_ok_and(|n| n.trim() == "Test pad 1 (luneo)") && e.file_name().to_string_lossy().starts_with("event"))
            .expect("event node for the pad");
        let dev = format!("/dev/input/{}", node.file_name().to_string_lossy());
        let f = OpenOptions::new().read(true).write(true).open(&dev).expect("open the pad's event node");
        // EVIOCSFF: upload a rumble (strong 0x4000, weak 0x2000), then play it.
        let mut eff = [0u8; 48];
        eff[0..2].copy_from_slice(&FF_RUMBLE.to_ne_bytes());
        eff[2..4].copy_from_slice(&(-1i16).to_ne_bytes());
        eff[16..18].copy_from_slice(&0x4000u16.to_ne_bytes());
        eff[18..20].copy_from_slice(&0x2000u16.to_ne_bytes());
        let (tx, rx) = std::sync::mpsc::channel();
        let raw = f.as_raw_fd();
        std::thread::spawn(move || {
            const EVIOCSFF: u64 = (1 << 30) | (48 << 16) | ((b'E' as u64) << 8) | 0x80;
            // SAFETY: struct ff_effect sized buffer.
            let r = unsafe { libc::ioctl(raw, EVIOCSFF as _, eff.as_mut_ptr()) };
            tx.send((r, i16::from_ne_bytes([eff[2], eff[3]]))).unwrap();
        });
        let mut got = None;
        for _ in 0..200 {
            let r = pads.poll();
            if let Ok(x) = rx.try_recv() {
                got = Some(x);
            }
            if got.is_some() && r.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let (r, id) = got.expect("upload answered");
        assert_eq!(r, 0, "upload accepted");
        (&f).write_all(&event(EV_FF, id as u16, 1)).unwrap();
        let mut rumble = Vec::new();
        for _ in 0..100 {
            rumble = pads.poll();
            if !rumble.is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(rumble, vec![("dev".to_string(), rumble_payload(0, 0x4000, 0x2000))]);
        pads.drop_device("dev");
    }
}
