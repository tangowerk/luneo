//! Fingerprint through fprintd (system bus), on its own thread.
//!
//! Claims the default reader for the current user and keeps a verification running from the
//! moment the session is locked, in parallel to the password field. A match unlocks; after
//! [`MAX_NO_MATCH`] misses the reader is released and only the password is left. fprintd
//! releases the claim by itself when our bus name goes away (unlock = process exit).

use std::time::Duration;

use dbus::blocking::Connection;
use dbus::message::MatchRule;

const FPRINTD: &str = "net.reactivated.Fprint";
const MANAGER: &str = "/net/reactivated/Fprint/Manager";
const DEVICE: &str = "net.reactivated.Fprint.Device";
const CALL: Duration = Duration::from_secs(5);

/// Misses before the fingerprint gives up for this lock.
pub const MAX_NO_MATCH: u32 = 5;

/// What the lock screen shows about the fingerprint.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// Reader claimed, waiting for a finger.
    Ready,
    /// A scan did not match (count so far).
    NoMatch(u32),
    /// Scan unusable; the message says why (too short, not centred …).
    Retry(String),
    Match,
    /// Fingerprint not available for this lock (no reader, no prints, busy, too many misses).
    Off(String),
}

/// Starts the worker; events arrive through `tx`. `misses` counts earlier misses of this lock
/// (a restarted worker must not grant fresh attempts).
pub fn start(tx: calloop::channel::Sender<Event>, misses: u32) {
    let r = std::thread::Builder::new().name("fprint".into()).spawn(move || {
        let e = run(&tx, misses).err().unwrap_or_else(|| "stopped".into());
        let _ = tx.send(Event::Off(e));
    });
    if let Err(e) = r {
        eprintln!("luneo-lock: fingerprint thread: {e}");
    }
}

fn run(tx: &calloop::channel::Sender<Event>, mut misses: u32) -> Result<(), String> {
    if misses >= MAX_NO_MATCH {
        return Err("too many attempts".into());
    }
    let conn = Connection::new_system().map_err(|e| format!("system bus: {e}"))?;
    let mgr = conn.with_proxy(FPRINTD, MANAGER, CALL);
    let (dev,): (dbus::Path<'static>,) = mgr
        .method_call("net.reactivated.Fprint.Manager", "GetDefaultDevice", ())
        .map_err(|e| short(&e, "no fingerprint reader"))?;
    let dev_proxy = conn.with_proxy(FPRINTD, dev.clone(), CALL);
    let (prints,): (Vec<String>,) =
        dev_proxy.method_call(DEVICE, "ListEnrolledFingers", ("",)).map_err(|e| short(&e, "no enrolled fingers"))?;
    if prints.is_empty() {
        return Err("no enrolled fingers".into());
    }
    // Signals on the system bus can be sent by anyone: only fprintd's unique name counts
    // (a forged VerifyStatus "verify-match" would otherwise unlock).
    let bus = conn.with_proxy("org.freedesktop.DBus", "/org/freedesktop/DBus", CALL);
    let (owner,): (String,) =
        bus.method_call("org.freedesktop.DBus", "GetNameOwner", (FPRINTD,)).map_err(|e| short(&e, "fprintd not running"))?;
    claim(&dev_proxy)?;

    // VerifyStatus(result, done): collect into a shared slot, handled after each process().
    let status: std::sync::Arc<std::sync::Mutex<Vec<(String, bool)>>> = Default::default();
    let s = status.clone();
    let rule = MatchRule::new_signal(DEVICE, "VerifyStatus").with_path(dev.clone()).with_sender(owner.clone());
    let expected = owner.clone();
    conn.add_match(rule, move |(result, done): (String, bool), _, msg: &dbus::Message| {
        if msg.sender().as_deref() == Some(expected.as_str()) {
            s.lock().expect("status").push((result, done));
        }
        true
    })
    .map_err(|e| e.to_string())?;
    // fprintd restarting gets a new unique name: give up (the lock restarts the worker).
    let gone = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let g = gone.clone();
    let rule = MatchRule::new_signal("org.freedesktop.DBus", "NameOwnerChanged").with_sender("org.freedesktop.DBus");
    conn.add_match(rule, move |(name, _old, _new): (String, String, String), _, msg: &dbus::Message| {
        if name == FPRINTD && msg.sender().as_deref() == Some("org.freedesktop.DBus") {
            g.store(true, std::sync::atomic::Ordering::SeqCst);
        }
        true
    })
    .map_err(|e| e.to_string())?;

    dev_proxy.method_call::<(), _, _, _>(DEVICE, "VerifyStart", ("any",)).map_err(|e| short(&e, "reader busy"))?;
    let _ = tx.send(Event::Ready);
    loop {
        // Long timeout: nothing else to do on this thread, and no idle wakeups.
        conn.process(Duration::from_secs(3600)).map_err(|e| e.to_string())?;
        if gone.load(std::sync::atomic::Ordering::SeqCst) {
            return Err("fprintd restarted".into());
        }
        let batch: Vec<_> = status.lock().expect("status").drain(..).collect();
        for (result, done) in batch {
            match result.as_str() {
                "verify-match" => {
                    let _ = tx.send(Event::Match);
                    let _ = dev_proxy.method_call::<(), _, _, _>(DEVICE, "VerifyStop", ());
                    // The process exits on unlock; park here meanwhile.
                    loop {
                        std::thread::park();
                    }
                }
                "verify-no-match" => {
                    misses += 1;
                    if misses >= MAX_NO_MATCH {
                        let _ = dev_proxy.method_call::<(), _, _, _>(DEVICE, "VerifyStop", ());
                        let _ = dev_proxy.method_call::<(), _, _, _>(DEVICE, "Release", ());
                        return Err("too many attempts".into());
                    }
                    let _ = tx.send(Event::NoMatch(misses));
                }
                "verify-retry-scan" => {
                    let _ = tx.send(Event::Retry("try again".into()));
                }
                "verify-swipe-too-short" => {
                    let _ = tx.send(Event::Retry("too short".into()));
                }
                "verify-finger-not-centered" => {
                    let _ = tx.send(Event::Retry("not centred".into()));
                }
                "verify-remove-and-retry" => {
                    let _ = tx.send(Event::Retry("lift and retry".into()));
                }
                "verify-disconnected" => return Err("reader disconnected".into()),
                other => return Err(format!("reader error ({other})")),
            }
            if done {
                // A finished verification is restarted for the next try.
                let _ = dev_proxy.method_call::<(), _, _, _>(DEVICE, "VerifyStop", ());
                dev_proxy.method_call::<(), _, _, _>(DEVICE, "VerifyStart", ("any",)).map_err(|e| short(&e, "reader busy"))?;
            }
        }
    }
}

/// Claims the reader; another program (sudo, polkit) may hold it briefly, so retry a few times.
fn claim(dev: &dbus::blocking::Proxy<'_, &Connection>) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..5 {
        match dev.method_call::<(), _, _, _>(DEVICE, "Claim", ("",)) {
            Ok(()) => return Ok(()),
            Err(e) => {
                last = short(&e, "reader busy");
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
    Err(last)
}

fn short(e: &dbus::Error, fallback: &str) -> String {
    match e.name() {
        Some("net.reactivated.Fprint.Error.NoEnrolledPrints") => "no enrolled fingers".into(),
        Some("net.reactivated.Fprint.Error.AlreadyInUse") => "reader busy".into(),
        Some("net.reactivated.Fprint.Error.NoSuchDevice") => "no fingerprint reader".into(),
        Some("org.freedesktop.DBus.Error.ServiceUnknown") => "fprintd not installed".into(),
        Some("org.freedesktop.DBus.Error.NameHasNoOwner") => "fprintd not running".into(),
        _ => {
            eprintln!("luneo-lock: fprintd: {e}");
            fallback.into()
        }
    }
}
