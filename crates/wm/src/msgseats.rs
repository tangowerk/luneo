//! `luneo-wm msg seats [S]`: binds every wl_seat announced to it, as sctk and GTK clients do,
//! and prints each seat's name as it comes; after S seconds (default 0) it prints the seats it
//! holds and exits 0 if the connection is still alive. Regression check for the test seats (A-15):
//! a seat this client may not use must never be announced to it (a refused bind kills the
//! connection: "global wl_seat (N) is unavailable").

use std::time::{Duration, Instant};

use wayland_client::protocol::{wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, QueueHandle};

#[derive(Default)]
struct St {
    seats: Vec<(wl_seat::WlSeat, String)>,
}

impl Dispatch<wl_registry::WlRegistry, ()> for St {
    fn event(st: &mut St, r: &wl_registry::WlRegistry, e: wl_registry::Event, _: &(), _: &Connection, qh: &QueueHandle<St>) {
        match e {
            wl_registry::Event::Global { name, interface, version } if interface == "wl_seat" && version >= 2 => {
                let s: wl_seat::WlSeat = r.bind(name, version.min(5), qh, ());
                st.seats.push((s, String::new()));
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, ()> for St {
    fn event(st: &mut St, s: &wl_seat::WlSeat, e: wl_seat::Event, _: &(), _: &Connection, _: &QueueHandle<St>) {
        if let wl_seat::Event::Name { name } = e
            && let Some(x) = st.seats.iter_mut().find(|x| x.0 == *s)
        {
            println!("{{\"event\":\"seat\",\"name\":{name:?}}}");
            x.1 = name;
        }
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let secs: f64 = args.get(1).map_or(Ok(0.0), |s| s.parse().map_err(|_| "bad seconds"))?;
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let mut q = conn.new_event_queue();
    conn.display().get_registry(&q.handle(), ());
    let mut st = St::default();
    let end = Instant::now() + Duration::from_secs_f64(secs);
    // Globals, then the names of the seats bound.
    q.roundtrip(&mut st).map_err(|e| format!("connection lost: {e}"))?;
    loop {
        q.roundtrip(&mut st).map_err(|e| format!("connection lost: {e}"))?;
        use std::io::Write;
        let _ = std::io::stdout().flush();
        if Instant::now() >= end {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let names: Vec<String> = st.seats.iter().map(|s| format!("{:?}", s.1)).collect();
    println!("{{\"alive\":true,\"seats\":[{}]}}", names.join(","));
    Ok(())
}
