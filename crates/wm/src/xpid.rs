//! The pids of X11 windows (A-11): every X app's toplevel is a window of xwayland-satellite, so
//! its Wayland client pid is the satellite's. luneod needs the app's (island routing by program
//! and working folder, notification focus), so luneo-wm asks the X server.
//!
//! On demand only: when a satellite window is placed or renamed and has no X window yet, a short
//! X connection on a thread of its own (the X server must never stall luneo-wm: Xwayland may be
//! waiting for satellite, which may be waiting for us) reads the top-level windows (the root's
//! mapped children; `_NET_CLIENT_LIST` where a window manager keeps one), each window's
//! `WM_CLASS`, title and pid (XRes LocalClientPID: the connection's real pid; `_NET_WM_PID` when
//! XRes has none), and closes again. Nothing is watched in between: no cost while no X app
//! appears.
//!
//! Matching: satellite names its toplevel after the X window (app id = WM_CLASS class, title =
//! `_NET_WM_NAME`/`WM_NAME`), but tells nobody which X window it is. A window takes the first
//! X window in that order with the same class and title that no other window took;
//! with no title match, the only free X window of its class. Two X windows of one app with the
//! same title may swap their pids (same program anyway, mostly the same process). Until matched,
//! a satellite window reports pid 0 (unknown), never the satellite's.

use std::os::unix::net::UnixStream;
use std::time::Duration;

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::channel::{Event, channel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};

use crate::state::Wm;

/// An X query that takes longer is cut (its socket shut down).
const QUERY_LIMIT: Duration = Duration::from_secs(3);

/// A top-level X window as the query saw it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct XWin {
    pub xid: u32,
    /// WM_CLASS: instance, class.
    pub instance: String,
    pub class: String,
    pub title: String,
    pub pid: i32,
}

#[derive(Default)]
pub struct XPid {
    /// luneo-wm window id → its X window.
    assigned: Vec<(u32, u32)>,
    /// A query runs: its socket (shut down at the limit) and the limit's timer.
    running: Option<(UnixStream, Option<RegistrationToken>)>,
    /// Something changed while a query ran: ask again when it ends.
    again: bool,
}

/// The satellite's windows that have no X window yet (placed ones; their order is creation order).
fn unmatched(wm: &Wm) -> Vec<u32> {
    let Some(sat) = crate::xwayland::satellite_pid(&wm.xwayland) else { return Vec::new() };
    wm.wins
        .iter()
        .filter(|w| w.placed && w.client_pid == sat as i32 && !wm.xpid.assigned.iter().any(|(id, _)| *id == w.id))
        .map(|w| w.id)
        .collect()
}

/// A window was placed or renamed: X windows without a pid get one asked for.
pub fn check(wm: &mut Wm) {
    let ids: Vec<u32> = wm.xpid.assigned.iter().map(|(id, _)| *id).collect();
    for id in ids {
        if wm.win(id).is_none() {
            wm.xpid.assigned.retain(|(w, _)| *w != id);
        }
    }
    if unmatched(wm).is_empty() {
        return;
    }
    if wm.xpid.running.is_some() {
        wm.xpid.again = true;
        return;
    }
    let Some(display) = crate::xwayland::display() else { return };
    let path = format!("/tmp/.X11-unix/X{}", display.trim_start_matches(':'));
    let stream = match UnixStream::connect(&path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("luneo-wm: X pids: {path}: {e}");
            return;
        }
    };
    let Ok(cut) = stream.try_clone() else { return };
    let (tx, rx) = channel::<Result<Vec<XWin>, String>>();
    std::thread::spawn(move || {
        let _ = tx.send(query(stream));
    });
    let _ = wm.handle.insert_source(rx, |ev, _, wm| {
        if let Event::Msg(res) = ev {
            done(wm, res);
        }
    });
    let limit = wm
        .handle
        .insert_source(Timer::from_duration(QUERY_LIMIT), |_, _, wm| {
            if let Some((s, t)) = wm.xpid.running.as_mut() {
                *t = None; // this timer ends by returning Drop
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
            TimeoutAction::Drop
        })
        .ok();
    wm.xpid.running = Some((cut, limit));
}

/// The query's answer: unmatched windows take their X windows' pids.
fn done(wm: &mut Wm, res: Result<Vec<XWin>, String>) {
    if let Some((_, Some(t))) = wm.xpid.running.take() {
        wm.handle.remove(t);
    }
    match res {
        Ok(xs) => {
            let wins: Vec<(u32, String, String)> = unmatched(wm)
                .into_iter()
                .filter_map(|id| wm.win(id).map(|w| (id, w.app_id.clone(), w.title.clone())))
                .collect();
            let taken: Vec<u32> = wm.xpid.assigned.iter().map(|(_, x)| *x).collect();
            for (id, xid, pid) in assign(&wins, &taken, &xs) {
                wm.xpid.assigned.push((id, xid));
                if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
                    w.pid = pid;
                }
                wm.windows_dirty.insert(id);
                crate::proto::changed(wm);
            }
        }
        Err(e) => eprintln!("luneo-wm: X pids: {e}"),
    }
    if std::mem::take(&mut wm.xpid.again) {
        check(wm);
    }
}

/// Which X window each unmatched window is: (window id, xid, pid). `wins` in creation order,
/// `taken` the X windows other windows have.
pub fn assign(wins: &[(u32, String, String)], taken: &[u32], xs: &[XWin]) -> Vec<(u32, u32, i32)> {
    let mut used: Vec<u32> = taken.to_vec();
    let mut out = Vec::new();
    for (id, app_id, title) in wins {
        let free = |x: &&XWin| {
            !used.contains(&x.xid)
                && x.pid > 0
                && (x.class.eq_ignore_ascii_case(app_id) || x.instance.eq_ignore_ascii_case(app_id))
        };
        let by_title = xs.iter().filter(free).find(|x| x.title == *title);
        let only = || {
            let mut c = xs.iter().filter(free);
            let first = c.next();
            if c.next().is_none() { first } else { None }
        };
        if let Some(x) = by_title.or_else(only) {
            used.push(x.xid);
            out.push((*id, x.xid, x.pid));
        }
    }
    out
}

/// One look at the X server (thread): the client list with class, title and pid.
fn query(stream: UnixStream) -> Result<Vec<XWin>, String> {
    use x11rb::connection::{Connection, RequestConnection};
    use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
    use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState, Window};
    use x11rb::rust_connection::{DefaultStream, RustConnection};

    let e = |e: &dyn std::fmt::Display| e.to_string();
    let (stream, _) = DefaultStream::from_unix_stream(stream).map_err(|x| e(&x))?;
    let conn = RustConnection::connect_to_stream(stream, 0).map_err(|x| e(&x))?;
    let root = conn.setup().roots.first().ok_or("no X screen")?.root;
    let atom = |name: &[u8]| -> Result<u32, String> {
        Ok(conn.intern_atom(false, name).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?.atom)
    };
    let (client_list, net_name, utf8, net_pid) =
        (atom(b"_NET_CLIENT_LIST")?, atom(b"_NET_WM_NAME")?, atom(b"UTF8_STRING")?, atom(b"_NET_WM_PID")?);
    let prop = |w: Window, p: u32, t: u32| -> Option<x11rb::protocol::xproto::GetPropertyReply> {
        conn.get_property(false, w, p, t, 0, 4096).ok()?.reply().ok().filter(|r| r.format != 0)
    };
    // _NET_CLIENT_LIST (map order) where the window manager keeps one (satellite 0.8 doesn't):
    // else the root's mapped children (stacking order, bottom first).
    let list: Vec<u32> = match prop(root, client_list, AtomEnum::WINDOW.into()).and_then(|r| r.value32().map(|v| v.collect())) {
        Some(l) => l,
        None => {
            let tree = conn.query_tree(root).map_err(|x| e(&x))?.reply().map_err(|x| e(&x))?;
            tree.children
                .into_iter()
                .filter(|w| {
                    let a = conn.get_window_attributes(*w).ok().and_then(|c| c.reply().ok());
                    a.is_some_and(|a| a.map_state == MapState::VIEWABLE && !a.override_redirect)
                })
                .collect()
        }
    };
    let has_res = conn
        .extension_information(x11rb::protocol::res::X11_EXTENSION_NAME)
        .map_err(|x| e(&x))?
        .is_some();
    let mut out = Vec::new();
    for xid in list {
        let class = prop(xid, AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into()).map(|r| r.value).unwrap_or_default();
        if class.is_empty() {
            continue; // not an app's window (satellite's own, a frame)
        }
        let mut parts = class.split(|b| *b == 0).map(|s| String::from_utf8_lossy(s).into_owned());
        let (instance, class) = (parts.next().unwrap_or_default(), parts.next().unwrap_or_default());
        let title = prop(xid, net_name, utf8)
            .or_else(|| prop(xid, AtomEnum::WM_NAME.into(), AtomEnum::ANY.into()))
            .map(|r| String::from_utf8_lossy(&r.value).into_owned())
            .unwrap_or_default();
        let res_pid = has_res
            .then(|| {
                let spec = ClientIdSpec { client: xid, mask: ClientIdMask::LOCAL_CLIENT_PID };
                let ids = conn.res_query_client_ids(&[spec]).ok()?.reply().ok()?.ids;
                ids.iter().find(|i| i.spec.mask == ClientIdMask::LOCAL_CLIENT_PID).and_then(|i| i.value.first().copied())
            })
            .flatten();
        let net = || prop(xid, net_pid, AtomEnum::CARDINAL.into()).and_then(|r| r.value32()?.next());
        let pid = res_pid.or_else(net).unwrap_or(0) as i32;
        out.push(XWin { xid, instance, class, title, pid });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{XWin, assign};

    fn x(xid: u32, class: &str, title: &str, pid: i32) -> XWin {
        XWin { xid, instance: class.to_lowercase(), class: class.into(), title: title.into(), pid }
    }

    fn w(id: u32, app_id: &str, title: &str) -> (u32, String, String) {
        (id, app_id.into(), title.into())
    }

    #[test]
    fn a_window_takes_its_x_window_by_class_and_title() {
        let xs = [x(10, "XTerm", "vim", 100), x(11, "XEyes", "xeyes", 200), x(12, "XTerm", "htop", 300)];
        let got = assign(&[w(1, "XTerm", "htop"), w(2, "XEyes", "xeyes")], &[], &xs);
        assert_eq!(got, vec![(1, 12, 300), (2, 11, 200)]);
    }

    #[test]
    fn same_titles_go_in_map_order_and_each_x_window_once() {
        let xs = [x(10, "XTerm", "xterm", 100), x(11, "XTerm", "xterm", 101)];
        assert_eq!(assign(&[w(1, "XTerm", "xterm"), w(2, "XTerm", "xterm")], &[], &xs), vec![(1, 10, 100), (2, 11, 101)]);
        // The first one was matched before: the new window takes the other.
        assert_eq!(assign(&[w(2, "XTerm", "xterm")], &[10], &xs), vec![(2, 11, 101)]);
    }

    #[test]
    fn without_a_title_match_only_a_single_free_window_of_the_class() {
        let xs = [x(10, "Gimp", "GNU Image", 100)];
        assert_eq!(assign(&[w(1, "Gimp", "")], &[], &xs), vec![(1, 10, 100)]);
        let two = [x(10, "XTerm", "a", 100), x(11, "XTerm", "b", 101)];
        assert_eq!(assign(&[w(1, "XTerm", "c")], &[], &two), vec![]);
        // Instance name as app id, case aside; no pid: no match.
        assert_eq!(assign(&[w(1, "xterm", "a")], &[], &two), vec![(1, 10, 100)]);
        assert_eq!(assign(&[w(1, "XTerm", "a")], &[], &[x(10, "XTerm", "a", 0)]), vec![]);
    }
}
