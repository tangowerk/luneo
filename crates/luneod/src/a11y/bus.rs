//! AT-SPI wire layer: a private connection to the accessibility bus and pipelined method calls
//! (a batch of calls goes out at once, replies are matched by serial), so reading a tree of
//! thousands of nodes costs a few round trips per level instead of one per call.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use dbus::Message;
use dbus::arg::{Append, RefArg, Variant};
use dbus::channel::{BusType, Channel};
use dbus::message::MessageType;

pub const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
pub const COMPONENT: &str = "org.a11y.atspi.Component";
pub const ACTION: &str = "org.a11y.atspi.Action";
pub const TEXT: &str = "org.a11y.atspi.Text";
pub const EDITABLE: &str = "org.a11y.atspi.EditableText";
pub const VALUE: &str = "org.a11y.atspi.Value";
pub const SELECTION: &str = "org.a11y.atspi.Selection";
const PROPS: &str = "org.freedesktop.DBus.Properties";
pub const REGISTRY: &str = "org.a11y.atspi.Registry";
pub const ROOT: &str = "/org/a11y/atspi/accessible/root";

/// Calls in flight at once.
const WINDOW: usize = 512;

/// An accessible object: (bus name, object path).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Obj {
    pub bus: String,
    pub path: String,
}

impl Obj {
    pub fn new(bus: impl Into<String>, path: impl Into<String>) -> Obj {
        Obj { bus: bus.into(), path: path.into() }
    }

    /// The null object AT-SPI uses for "none".
    pub fn is_null(&self) -> bool {
        self.path == "/org/a11y/atspi/null" || self.bus.is_empty()
    }
}

/// One method call of a batch.
pub struct Call {
    pub obj: Obj,
    pub iface: &'static str,
    pub method: &'static str,
    pub args: Vec<Box<dyn Fn(&mut Message)>>,
}

impl Call {
    pub fn new(obj: &Obj, iface: &'static str, method: &'static str) -> Call {
        Call { obj: obj.clone(), iface, method, args: Vec::new() }
    }

    pub fn arg<T: Append + Clone + 'static>(mut self, v: T) -> Call {
        self.args.push(Box::new(move |m: &mut Message| m.append_all((v.clone(),))));
        self
    }

    /// `org.freedesktop.DBus.Properties.Get(iface, prop)`.
    pub fn prop(obj: &Obj, iface: &'static str, prop: &'static str) -> Call {
        Call::new(obj, PROPS, "Get").arg(iface.to_string()).arg(prop.to_string())
    }

    fn message(&self) -> Result<Message, String> {
        let mut m = Message::new_method_call(&self.obj.bus, &self.obj.path, self.iface, self.method)?;
        for a in &self.args {
            a(&mut m);
        }
        Ok(m)
    }
}

pub struct Bus {
    ch: Channel,
}

/// The accessibility bus address (from the session bus' `org.a11y.Bus`).
fn address() -> Result<String, String> {
    if let Ok(a) = std::env::var("AT_SPI_BUS_ADDRESS")
        && !a.is_empty()
    {
        return Ok(a);
    }
    let mut session = Channel::get_private(BusType::Session).map_err(|e| format!("session bus: {e}"))?;
    session.register().map_err(|e| format!("session bus: {e}"))?;
    let m = Message::new_method_call("org.a11y.Bus", "/org/a11y/bus", "org.a11y.Bus", "GetAddress")?;
    let r = session.send_with_reply_and_block(m, Duration::from_secs(3)).map_err(|e| format!("org.a11y.Bus: {e}"))?;
    r.read1::<String>().map_err(|e| format!("org.a11y.Bus: {e}"))
}

impl Bus {
    pub fn connect() -> Result<Bus, String> {
        let addr = address()?;
        let mut ch = Channel::open_private(&addr).map_err(|e| format!("a11y bus {addr}: {e}"))?;
        ch.register().map_err(|e| format!("a11y bus: {e}"))?;
        Ok(Bus { ch })
    }

    pub fn connected(&self) -> bool {
        self.ch.is_connected()
    }

    /// Runs the calls (pipelined) and returns each reply in order; None: error or no reply
    /// within `timeout` (counted from the start of the batch).
    pub fn batch(&self, calls: &[Call], timeout: Duration) -> Vec<Option<Message>> {
        let start = Instant::now();
        let mut out: Vec<Option<Message>> = (0..calls.len()).map(|_| None).collect();
        let mut waiting: HashMap<u32, usize> = HashMap::new();
        let mut next = 0;
        loop {
            while next < calls.len() && waiting.len() < WINDOW {
                if let Ok(m) = calls[next].message()
                    && let Ok(serial) = self.ch.send(m)
                {
                    waiting.insert(serial, next);
                }
                next += 1;
            }
            if waiting.is_empty() && next >= calls.len() {
                break;
            }
            let left = timeout.saturating_sub(start.elapsed());
            if left.is_zero() {
                break;
            }
            self.ch.flush();
            match self.ch.blocking_pop_message(left.min(Duration::from_millis(250))) {
                Ok(Some(m)) => {
                    let Some(rs) = m.get_reply_serial() else { continue };
                    let Some(i) = waiting.remove(&rs) else { continue };
                    if m.msg_type() == MessageType::MethodReturn {
                        out[i] = Some(m);
                    }
                }
                Ok(None) => {}
                Err(_) => break,
            }
        }
        // Replies still on their way must not be taken for a later batch's (serials never
        // repeat, so stragglers are simply dropped by the `waiting` lookup above).
        out
    }

    pub fn call(&self, c: Call, timeout: Duration) -> Option<Message> {
        self.batch(&[c], timeout).pop().flatten()
    }

    /// The unix pid behind a bus name.
    pub fn pid_of(&self, names: &[String]) -> Vec<Option<u32>> {
        let dbus = Obj::new("org.freedesktop.DBus", "/org/freedesktop/DBus");
        let calls: Vec<Call> = names
            .iter()
            .map(|n| Call::new(&dbus, "org.freedesktop.DBus", "GetConnectionUnixProcessID").arg(n.clone()))
            .collect();
        self.batch(&calls, Duration::from_secs(2)).into_iter().map(|m| m.and_then(|m| m.read1::<u32>().ok())).collect()
    }
}

// ---------------------------------------------------------------------------------------------
// Reply decoding

pub fn obj_list(m: &Message) -> Vec<Obj> {
    m.read1::<Vec<(String, dbus::Path)>>()
        .map(|v| v.into_iter().map(|(b, p)| Obj::new(b, p.to_string())).collect())
        .unwrap_or_default()
}

pub fn obj(m: &Message) -> Option<Obj> {
    m.read1::<(String, dbus::Path)>().ok().map(|(b, p)| Obj::new(b, p.to_string()))
}

/// A `Properties.Get` reply as a string.
pub fn prop_str(m: &Message) -> Option<String> {
    let v = m.read1::<Variant<Box<dyn RefArg>>>().ok()?;
    v.0.as_str().map(str::to_string)
}

pub fn prop_f64(m: &Message) -> Option<f64> {
    let v = m.read1::<Variant<Box<dyn RefArg>>>().ok()?;
    v.0.as_f64().or_else(|| v.0.as_i64().map(|x| x as f64))
}

pub fn prop_i64(m: &Message) -> Option<i64> {
    let v = m.read1::<Variant<Box<dyn RefArg>>>().ok()?;
    v.0.as_i64().or_else(|| v.0.as_u64().map(|x| x as i64))
}

/// State bits (two u32 words) as one u64.
pub fn states(m: &Message) -> u64 {
    match m.read1::<Vec<u32>>() {
        Ok(v) => v.first().copied().unwrap_or(0) as u64 | (v.get(1).copied().unwrap_or(0) as u64) << 32,
        Err(_) => 0,
    }
}

pub fn extents(m: &Message) -> Option<(i32, i32, i32, i32)> {
    m.read1::<(i32, i32, i32, i32)>().ok()
}
