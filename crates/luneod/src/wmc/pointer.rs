//! Where the pointer is on luneo-wm (luneo_wm_v1 v7 query_pointer): asked once per call over a
//! short connection of its own, as activation tokens are (the main connection's queue is driven
//! by the event loop and can't be waited on here). luneo-wm answers luneod's processes only. A
//! repeat within [`FRESH`] (a drag asks on every motion) gets the last answer.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_callback, wl_registry};
use wayland_client::{Connection, Dispatch, QueueHandle};

use super::{INTERFACE, Wm, ev};

/// The longest an answer may take (luneo-wm answers at once; this guards a hung compositor).
const WAIT: Duration = Duration::from_millis(300);
/// How long an answer counts as the pointer's place now.
const FRESH: Duration = Duration::from_millis(8);

/// The pointer: its output, the point in the screen layout (logical px, as Hyprland's
/// cursorpos), the world point under it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Pointer {
    pub output: String,
    pub x: i32,
    pub y: i32,
    pub world_x: i32,
    pub world_y: i32,
}

thread_local! {
    static LAST: RefCell<Option<(Instant, Pointer)>> = const { RefCell::new(None) };
}

#[derive(Default)]
struct St {
    wm: Option<(u32, u32)>,
    synced: bool,
    pointer: Option<Pointer>,
}

/// Asks luneo-wm where the pointer is.
pub fn query() -> Result<Pointer, String> {
    if let Some(p) = LAST.with(|l| l.borrow().as_ref().filter(|(t, _)| t.elapsed() < FRESH).map(|(_, p)| p.clone())) {
        return Ok(p);
    }
    let conn = crate::activation::connect()?;
    let mut q = conn.new_event_queue::<St>();
    let qh = q.handle();
    let mut st = St::default();
    let until = Instant::now() + WAIT;
    let registry = conn.display().get_registry(&qh, ());
    conn.display().sync(&qh, ());
    crate::activation::wait(&conn, &mut q, &mut st, until, |s| s.synced)?;
    let (name, version) = st.wm.ok_or("no luneo_wm_v1")?;
    if version < 7 {
        return Err("this luneo-wm doesn't report the pointer (needs luneo_wm_v1 v7)".into());
    }
    let wm: Wm = registry.bind(name, 7, &qh, ());
    wm.query_pointer();
    let r = crate::activation::wait(&conn, &mut q, &mut st, until, |s| s.pointer.is_some());
    wm.destroy();
    let _ = conn.flush();
    r?;
    let p = st.pointer.take().ok_or("no answer")?;
    LAST.with(|l| *l.borrow_mut() = Some((Instant::now(), p.clone())));
    Ok(p)
}

impl Dispatch<wl_registry::WlRegistry, ()> for St {
    fn event(st: &mut Self, _: &wl_registry::WlRegistry, ev: wl_registry::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_registry::Event::Global { name, interface, version } = ev
            && interface == INTERFACE
        {
            st.wm = Some((name, version));
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for St {
    fn event(st: &mut Self, _: &wl_callback::WlCallback, ev: wl_callback::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_callback::Event::Done { .. } = ev {
            st.synced = true;
        }
    }
}

/// The state luneo-wm sends a new binding (islands, windows …) is not needed here.
impl Dispatch<Wm, ()> for St {
    fn event(st: &mut Self, _: &Wm, ev: ev::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let ev::Event::Pointer { output, x, y, world_x, world_y } = ev {
            st.pointer = Some(Pointer { output, x, y, world_x, world_y });
        }
    }
}
