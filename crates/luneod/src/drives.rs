//! Removable drives (B-045, replaces udiskie): a filesystem that appears on a removable drive (or
//! on a disk image the user set up) is mounted through UDisks2 and announced by a toast with
//! Open; `drive.eject` unmounts it and powers the drive off. Mounting runs `udisksctl` as a
//! child (a slow stick must not block luneod); the list of drives comes from UDisks2's
//! object manager and is re-read when UDisks2 reports a change (no idle cost).

use std::cell::Cell;
use std::collections::HashMap;
use std::os::fd::{AsFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::Duration;

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use dbus::arg::{PropMap, RefArg, prop_cast};
use dbus::blocking::LocalConnection;
use dbus::channel::MatchingReceiver;
use dbus::message::MatchRule;
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{Item, Kind, Target, Urgency};

const UD: &str = "org.freedesktop.UDisks2";
const UD_PATH: &str = "/org/freedesktop/UDisks2";
const BLOCK: &str = "org.freedesktop.UDisks2.Block";
const FS: &str = "org.freedesktop.UDisks2.Filesystem";
const DRIVE: &str = "org.freedesktop.UDisks2.Drive";
const LOOP: &str = "org.freedesktop.UDisks2.Loop";
const TIMEOUT: Duration = Duration::from_millis(1500);

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    /// UDisks2 object path of the block device.
    pub object: String,
    /// /dev/sdb1
    pub device: String,
    /// Filesystem label, else the drive's model, else the device name.
    pub label: String,
    pub mount: Option<String>,
    pub size: u64,
    /// May be mounted automatically: removable media or an image the user set up.
    pub auto: bool,
    /// The drive can be powered off after unmounting (USB).
    pub power_off: bool,
}

#[derive(Default)]
pub struct State {
    conn: Option<LocalConnection>,
    pub list: Vec<Drive>,
    /// Filesystem objects that appeared since the last read.
    added: Rc<std::cell::RefCell<Vec<String>>>,
    dirty: Rc<Cell<bool>>,
    scheduled: bool,
    pub error: Option<String>,
}

struct Fd(RawFd);
impl AsFd for Fd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the connection, which lives in `App` as long as the source.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

fn bytes(v: Option<&Vec<u8>>) -> String {
    v.map(|b| String::from_utf8_lossy(b.split(|c| *c == 0).next().unwrap_or_default()).to_string()).unwrap_or_default()
}

type Objects = HashMap<dbus::Path<'static>, HashMap<String, PropMap>>;

/// The drives worth showing: filesystems that aren't system ones, from GetManagedObjects.
fn read(conn: &LocalConnection, uid: u32) -> Result<Vec<Drive>, String> {
    read_with(conn, uid, false)
}

/// `all`: every filesystem, system ones too (for the bus test).
fn read_with(conn: &LocalConnection, uid: u32, all: bool) -> Result<Vec<Drive>, String> {
    let p = conn.with_proxy(UD, UD_PATH, TIMEOUT);
    let (objs,): (Objects,) = p.method_call("org.freedesktop.DBus.ObjectManager", "GetManagedObjects", ()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for (path, ifaces) in &objs {
        let (Some(b), Some(fs)) = (ifaces.get(BLOCK), ifaces.get(FS)) else { continue };
        if !all && prop_cast::<bool>(b, "HintIgnore").copied().unwrap_or(false) || !all && prop_cast::<bool>(b, "HintSystem").copied().unwrap_or(true) && ifaces.get(LOOP).is_none() {
            continue;
        }
        let drive_path = prop_cast::<dbus::Path>(b, "Drive").map(|p| p.to_string()).unwrap_or_default();
        let drive = objs.iter().find(|(p, _)| p.to_string() == drive_path).and_then(|(_, i)| i.get(DRIVE));
        let removable = drive.is_some_and(|d| {
            prop_cast::<bool>(d, "Removable").copied().unwrap_or(false) || prop_cast::<bool>(d, "MediaRemovable").copied().unwrap_or(false)
        });
        let mine = ifaces.get(LOOP).is_some_and(|l| prop_cast::<u32>(l, "SetupByUID").copied() == Some(uid));
        if !all && !removable && !mine {
            continue;
        }
        let device = bytes(prop_cast::<Vec<u8>>(b, "PreferredDevice").or_else(|| prop_cast::<Vec<u8>>(b, "Device")));
        let label = prop_cast::<String>(b, "IdLabel").cloned().filter(|s| !s.is_empty()).unwrap_or_else(|| {
            drive.and_then(|d| prop_cast::<String>(d, "Model").cloned()).filter(|s| !s.is_empty()).unwrap_or_else(|| device.trim_start_matches("/dev/").to_string())
        });
        let mount = fs
            .get("MountPoints")
            .and_then(|v| v.0.as_iter())
            .and_then(|mut it| it.next().and_then(|m| m.as_iter().map(|bs| bs.filter_map(|x| x.as_u64()).map(|x| x as u8).collect::<Vec<u8>>())))
            .map(|b| bytes(Some(&b)))
            .filter(|s| !s.is_empty());
        out.push(Drive {
            object: path.to_string(),
            device,
            label,
            mount,
            size: prop_cast::<u64>(b, "Size").copied().unwrap_or(0),
            auto: prop_cast::<bool>(b, "HintAuto").copied().unwrap_or(false) || mine || removable,
            power_off: drive.is_some_and(|d| prop_cast::<bool>(d, "CanPowerOff").copied().unwrap_or(false)),
        });
    }
    out.sort_by(|a, b| a.device.cmp(&b.device));
    Ok(out)
}

fn uid() -> u32 {
    // SAFETY: getuid has no preconditions.
    unsafe { libc::getuid() }
}

pub fn start(app: &mut App) {
    if crate::guest() {
        return;
    }
    let conn = match dbus::channel::Channel::get_private(dbus::channel::BusType::System) {
        Ok(mut ch) => {
            ch.set_watch_enabled(true);
            LocalConnection::from(ch)
        }
        Err(e) => {
            app.core.drives.error = Some(e.to_string());
            return;
        }
    };
    let rules = [
        format!("type='signal',sender='{UD}',interface='org.freedesktop.DBus.ObjectManager'"),
        format!("type='signal',sender='{UD}',interface='org.freedesktop.DBus.Properties',member='PropertiesChanged',arg0='{FS}'"),
    ];
    for r in &rules {
        if let Err(e) = conn.add_match_no_cb(r) {
            eprintln!("luneod: drives: match {r}: {e}");
        }
    }
    let st = &mut app.core.drives;
    let (added, dirty) = (st.added.clone(), st.dirty.clone());
    conn.start_receive(
        MatchRule::new().with_type(dbus::MessageType::Signal),
        Box::new(move |msg, _| {
            if msg.member().as_deref() == Some("InterfacesAdded")
                && let Ok((path, ifaces)) = msg.read2::<dbus::Path, HashMap<String, PropMap>>()
                && ifaces.contains_key(FS)
            {
                added.borrow_mut().push(path.to_string());
            }
            dirty.set(true);
            true
        }),
    );
    let fd = conn.channel().watch().fd;
    match read(&conn, uid()) {
        Ok(l) => st.list = l,
        Err(e) => st.error = Some(e),
    }
    st.conn = Some(conn);
    let r = app.handle().insert_source(Generic::new(Fd(fd), Interest::READ, Mode::Level), |_, _, app: &mut App| {
        let Some(c) = &app.core.drives.conn else { return Ok(PostAction::Remove) };
        if c.channel().read_write(Some(Duration::ZERO)).is_err() {
            eprintln!("luneod: drives: system bus connection lost");
            return Ok(PostAction::Remove);
        }
        while c.process(Duration::ZERO).unwrap_or(false) {}
        schedule(app);
        Ok(PostAction::Continue)
    });
    if let Err(e) = r {
        eprintln!("luneod: drives source: {e}");
    }
}

/// Re-reads once UDisks2 has settled (a plug sends a burst of signals).
fn schedule(app: &mut App) {
    let st = &mut app.core.drives;
    if !st.dirty.get() || st.scheduled {
        return;
    }
    st.scheduled = true;
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_millis(300)), |_, _, app: &mut App| {
        let st = &mut app.core.drives;
        st.scheduled = false;
        st.dirty.set(false);
        let added: Vec<String> = std::mem::take(&mut *st.added.borrow_mut());
        if let Some(c) = &st.conn {
            match read(c, uid()) {
                Ok(l) => {
                    st.list = l;
                    st.error = None;
                }
                Err(e) => st.error = Some(e),
            }
        }
        if app.core.config.drives.automount {
            for obj in added {
                if let Some(d) = app.core.drives.list.iter().find(|d| d.object == obj && d.auto && d.mount.is_none()).cloned() {
                    mount(app, d);
                }
            }
        }
        if crate::panel::is_open(app) {
            crate::panel::refresh(app);
        }
        TimeoutAction::Drop
    });
}

fn toast(app: &mut App, id: &str, title: String, body: String, target: Option<Target>, action: Option<&str>) {
    let item = Item {
        id: format!("drive:{id}"),
        kind: Kind::Notice,
        source: "drives".into(),
        title,
        body,
        urgency: Urgency::Normal,
        target,
        action: action.map(str::to_string),
        dismissable: true,
        created: 0,
        read: false,
        opened: false,
        added: None,
        notif: None,
    };
    app.core.items.remove(&item.id);
    crate::status::add_item(app, item);
}

fn mount(app: &mut App, d: Drive) {
    let argv: Vec<String> = ["udisksctl", "mount", "--no-user-interaction", "-b", &d.device].iter().map(|s| s.to_string()).collect();
    let dev = d.device.clone();
    let r = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            if let Some(c) = &app.core.drives.conn
                && let Ok(l) = read(c, uid())
            {
                app.core.drives.list = l;
            }
            let now = app.core.drives.list.iter().find(|x| x.device == dev).cloned();
            match (code, now.and_then(|x| x.mount.clone().map(|m| (x, m)))) {
                (Some(0), Some((x, m))) => {
                    eprintln!("luneod: mounted {} at {m}", x.device);
                    toast(app, &x.device, format!("{} mounted", x.label), m.clone(), Some(Target::Open(m)), Some("Open"));
                }
                _ => {
                    eprintln!("luneod: mount {dev} failed ({code:?})");
                    toast(app, &dev, format!("Could not mount {}", d.label), format!("{dev} · udisksctl mount failed"), None, None);
                }
            }
        })),
    );
    if let Err(e) = r {
        eprintln!("luneod: mount {}: {e}", d.device);
    }
}

/// Finds a mounted drive by device, label or mount point (empty: the only / last mounted one).
fn find(app: &App, which: &str) -> Result<Drive, String> {
    let mounted: Vec<&Drive> = app.core.drives.list.iter().filter(|d| d.mount.is_some()).collect();
    let w = which.trim();
    let hit = if w.is_empty() {
        mounted.last().copied()
    } else {
        mounted.iter().copied().find(|d| d.device == w || d.label == w || d.mount.as_deref() == Some(w))
    };
    hit.cloned().ok_or_else(|| if w.is_empty() { "no removable drive is mounted".to_string() } else { format!("no mounted drive {w:?}") })
}

/// Unmounts (and powers off) a drive. Returns what happens.
pub fn eject(app: &mut App, which: &str, dry: bool) -> Result<String, String> {
    crate::guest_gate("drive.udisks")?;
    let d = find(app, which)?;
    let effect = format!("eject {} ({})", d.label, d.device);
    if dry {
        return Ok(effect);
    }
    let mut script = format!("udisksctl unmount --no-user-interaction -b '{}'", d.device.replace('\'', ""));
    if d.power_off {
        script.push_str(&format!(" && udisksctl power-off --no-user-interaction -b '{}'", d.device.replace('\'', "")));
    }
    let argv = vec!["sh".to_string(), "-c".to_string(), script];
    let (label, dev) = (d.label.clone(), d.device.clone());
    crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            if code == Some(0) {
                toast(app, &dev, format!("{label} can be removed"), dev.clone(), None, None);
            } else {
                toast(app, &dev, format!("Could not eject {label}"), "a program may still use it".into(), None, None);
            }
        })),
    )?;
    Ok(effect)
}

pub fn state(app: &App) -> Json {
    let st = &app.core.drives;
    json!({
        "connected": st.conn.is_some(),
        "error": st.error,
        "drives": st.list.iter().map(|d| json!({
            "device": d.device, "label": d.label, "mount": d.mount, "size": d.size, "auto": d.auto, "power_off": d.power_off,
        })).collect::<Vec<_>>(),
    })
}

/// "14.9 GB"
pub fn size_text(b: u64) -> String {
    let gb = b as f64 / 1e9;
    if gb >= 1.0 { format!("{gb:.1} GB") } else { format!("{:.0} MB", b as f64 / 1e6) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_bytes() {
        assert_eq!(bytes(Some(&b"/dev/sdb1\0".to_vec())), "/dev/sdb1");
        assert_eq!(bytes(None), "");
        assert_eq!(size_text(15_900_000_000), "15.9 GB");
        assert_eq!(size_text(512_000_000), "512 MB");
    }

    /// Reads the real UDisks2 objects: `cargo test -p luneod drives -- --ignored`.
    #[test]
    #[ignore]
    fn real_bus() {
        let conn = LocalConnection::new_system().unwrap();
        let all = read_with(&conn, uid(), true).unwrap();
        eprintln!("{all:#?}");
        assert!(all.iter().any(|d| d.mount.as_deref() == Some("/")), "root filesystem with its mount point");
        assert!(read(&conn, uid()).unwrap().iter().all(|d| d.mount.as_deref() != Some("/")), "no system drives");
    }
}
