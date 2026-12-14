//! The pids of X11 windows (A-11): every X app's toplevel is a window of xwayland-satellite, so
//! its Wayland client pid is the satellite's. luneod needs the app's (island routing by program
//! and working folder, notification focus), so luneo-wm asks the X server.
//!
//! On demand only: a new satellite toplevel waits at its first commit (placement, focus and its
//! initial configure held back, `hold`) while a short X connection on a thread of its own reads
//! the top-level windows (the root's mapped children; `_NET_CLIENT_LIST` where a window manager
//! keeps one), each window's `WM_CLASS`, title and pid (XRes LocalClientPID: the connection's
//! real pid; `_NET_WM_PID` when XRes has none), and closes again. The window is placed when the
//! answer comes or after `HOLD` at the latest, so luneod's first window event carries the pid.
//! Nothing X-related runs on luneo-wm's loop (connect included): Xwayland may be waiting for
//! satellite, which may be waiting for us. A query is cut after `QUERY_LIMIT`.
//!
//! A window not matched then is asked about again only when its own title changes (at most
//! `TRIES` queries per window); Wayland windows never cause one. Nothing is watched in between:
//! no cost while no X app appears.
//!
//! Matching: satellite names its toplevel after the X window (app id = WM_CLASS class, title =
//! `_NET_WM_NAME`/`WM_NAME`), but tells nobody which X window it is. A window takes the first
//! X window in that order with the same class and title that no other window took; with no title
//! match, the only free X window of its class, and only while no other satellite toplevel is
//! still unnamed (it could be that one's); such a match is checked again at the window's next
//! title change. Two X windows of one app with the same title may swap their pids (same program
//! anyway, mostly the same process). Until matched, a satellite window reports pid 0 (unknown),
//! never the satellite's.

use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::calloop::channel::{Event, channel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::wayland::compositor::with_states;
use smithay::wayland::shell::xdg::XdgToplevelSurfaceData;

use crate::state::Wm;

/// An X query that takes longer is cut (its socket shut down, its answer ignored).
const QUERY_LIMIT: Duration = Duration::from_secs(3);
/// A new X window waits for its pid at most this long before it is placed.
const HOLD: Duration = Duration::from_millis(300);
/// Queries per window at most (titles of X terminals change all the time).
const TRIES: u8 = 4;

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

struct Running {
    seq: u64,
    /// The thread's X socket once connected (shut down at the limit).
    sock: Arc<Mutex<Option<UnixStream>>>,
    limit: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct XPid {
    /// luneo-wm window id → its X window; true: matched by class alone (checked again later).
    assigned: Vec<(u32, u32, bool)>,
    /// Queries asked per window and the title asked with.
    tries: Vec<(u32, u8, String)>,
    /// New X windows waiting for their pid before placement, with the query that answers them.
    waiting: Vec<(u32, u64)>,
    hold: Option<RegistrationToken>,
    running: Option<Running>,
    seq: u64,
    /// Asked while a query ran: ask again when it ends.
    again: bool,
}

fn is_satellite(wm: &Wm, id: u32) -> bool {
    let Some(sat) = crate::xwayland::satellite_pid(&wm.xwayland) else { return false };
    wm.win(id).is_some_and(|w| w.client_pid == sat as i32)
}

/// A toplevel's app id and title as the client set them (placed or not).
fn names(wm: &Wm, id: u32) -> Option<(String, String)> {
    let t = wm.win(id)?.window.toplevel()?.clone();
    Some(with_states(t.wl_surface(), |s| {
        s.data_map
            .get::<XdgToplevelSurfaceData>()
            .map(|d| {
                let d = d.lock().unwrap();
                (d.app_id.clone().unwrap_or_default(), d.title.clone().unwrap_or_default())
            })
            .unwrap_or_default()
    }))
}

/// Forgets windows that are gone.
fn prune(wm: &mut Wm) {
    let alive = |wm: &Wm, id: u32| wm.win(id).is_some();
    let x = std::mem::take(&mut wm.xpid.assigned);
    wm.xpid.assigned = x.into_iter().filter(|(id, ..)| alive(wm, *id)).collect();
    let t = std::mem::take(&mut wm.xpid.tries);
    wm.xpid.tries = t.into_iter().filter(|(id, ..)| alive(wm, *id)).collect();
    let w = std::mem::take(&mut wm.xpid.waiting);
    wm.xpid.waiting = w.into_iter().filter(|(id, _)| alive(wm, *id)).collect();
}

/// A new toplevel's first commit: true when it is an X window that waits for its pid (placed by
/// `release`). Each window is held once.
pub fn hold(wm: &mut Wm, id: u32) -> bool {
    if wm.xpid.waiting.iter().any(|(w, _)| *w == id) {
        return true;
    }
    if !is_satellite(wm, id) || wm.xpid.tries.iter().any(|(w, ..)| *w == id) {
        return false;
    }
    // A query running now saw the X server before this window: the next one answers it.
    let busy = wm.xpid.running.is_some();
    if !ask(wm, id) {
        return false;
    }
    let by = if busy { wm.xpid.seq + 1 } else { wm.xpid.seq };
    wm.xpid.waiting.push((id, by));
    if wm.xpid.hold.is_none() {
        wm.xpid.hold = wm
            .handle
            .insert_source(Timer::from_duration(HOLD), |_, _, wm| {
                wm.xpid.hold = None; // this timer ends by returning Drop
                release(wm, u64::MAX);
                TimeoutAction::Drop
            })
            .ok();
    }
    true
}

/// A placed window's title or app id changed: an X window without a pid (or matched by class
/// alone) is asked about again.
pub fn renamed(wm: &mut Wm, id: u32) {
    if !is_satellite(wm, id) {
        return;
    }
    if wm.xpid.assigned.iter().any(|(w, _, by_class)| *w == id && !*by_class) {
        return;
    }
    let title = names(wm, id).map(|n| n.1).unwrap_or_default();
    if !may_ask(&wm.xpid.tries, id, &title) {
        return; // a class-only match stays (its X window must not look free to others)
    }
    // A class-only match is open again for the query (its pid stays until a better match), and
    // back when no query comes after all.
    let kept = wm.xpid.assigned.iter().position(|(w, ..)| *w == id).map(|i| wm.xpid.assigned.remove(i));
    if !ask(wm, id) {
        wm.xpid.assigned.extend(kept);
    }
}

/// Whether a window may be asked about (again): tries left and not asked with this title.
fn may_ask(tries: &[(u32, u8, String)], id: u32, title: &str) -> bool {
    tries.iter().find(|(w, ..)| *w == id).is_none_or(|(_, n, t)| *n < TRIES && t != title)
}

/// One more query for this window, unless it used its tries or was asked with this title.
/// False when no query will come.
fn ask(wm: &mut Wm, id: u32) -> bool {
    prune(wm);
    let title = names(wm, id).map(|n| n.1).unwrap_or_default();
    if !may_ask(&wm.xpid.tries, id, &title) {
        return false;
    }
    match wm.xpid.tries.iter_mut().find(|(w, ..)| *w == id) {
        Some((_, n, t)) => {
            *n += 1;
            *t = title;
        }
        None => wm.xpid.tries.push((id, 1, title)),
    }
    if wm.xpid.running.is_some() {
        wm.xpid.again = true;
        return true;
    }
    start(wm)
}

/// Starts a query on a thread (connect included).
fn start(wm: &mut Wm) -> bool {
    let Some(display) = crate::xwayland::display() else { return false };
    let path = format!("/tmp/.X11-unix/X{}", display.trim_start_matches(':'));
    wm.xpid.seq += 1;
    let seq = wm.xpid.seq;
    let sock: Arc<Mutex<Option<UnixStream>>> = Arc::default();
    let slot = sock.clone();
    let (tx, rx) = channel::<(u64, Result<Vec<XWin>, String>)>();
    let spawned = std::thread::Builder::new().name("luneo-wm-xpid".into()).spawn(move || {
        let res = UnixStream::connect(&path).map_err(|e| format!("{path}: {e}")).and_then(|s| {
            if let Ok(c) = s.try_clone() {
                *slot.lock().unwrap() = Some(c);
            }
            query(s)
        });
        let _ = tx.send((seq, res));
    });
    if let Err(e) = spawned {
        eprintln!("luneo-wm: X pids: {e}");
        return false;
    }
    let _ = wm.handle.insert_source(rx, |ev, _, wm| {
        if let Event::Msg((seq, res)) = ev {
            done(wm, seq, res);
        }
    });
    let limit = wm
        .handle
        .insert_source(Timer::from_duration(QUERY_LIMIT), move |_, _, wm| {
            if wm.xpid.running.as_ref().is_some_and(|r| r.seq == seq) {
                let r = wm.xpid.running.take().unwrap();
                if let Some(s) = r.sock.lock().unwrap().take() {
                    let _ = s.shutdown(std::net::Shutdown::Both);
                }
                eprintln!("luneo-wm: X pids: no answer within {QUERY_LIMIT:?}");
                release(wm, u64::MAX);
                if std::mem::take(&mut wm.xpid.again) {
                    start(wm);
                }
            }
            TimeoutAction::Drop
        })
        .ok();
    wm.xpid.running = Some(Running { seq, sock, limit });
    true
}

/// The query's answer: unmatched X windows take their pids, waiting ones are placed.
fn done(wm: &mut Wm, seq: u64, res: Result<Vec<XWin>, String>) {
    if !wm.xpid.running.as_ref().is_some_and(|r| r.seq == seq) {
        return; // cut at the limit: its windows were placed without a pid
    }
    if let Some(Running { limit: Some(t), .. }) = wm.xpid.running.take() {
        wm.handle.remove(t);
    }
    prune(wm);
    match res {
        Ok(xs) => {
            let sat: Vec<u32> = wm.wins.iter().map(|w| w.id).filter(|id| is_satellite(wm, *id)).collect();
            let open: Vec<u32> =
                sat.into_iter().filter(|id| !wm.xpid.assigned.iter().any(|(w, ..)| w == id)).collect();
            // Asked about: placed, or waiting; a toplevel not committed yet has no names to match.
            let asked: Vec<u32> = open
                .iter()
                .copied()
                .filter(|id| wm.xpid.waiting.iter().any(|(w, _)| w == id) || wm.win(*id).is_some_and(|w| w.placed))
                .collect();
            let by_class = asked.len() == open.len();
            let wins: Vec<(u32, String, String)> =
                asked.iter().filter_map(|id| names(wm, *id).map(|(a, t)| (*id, a, t))).collect();
            let taken: Vec<u32> = wm.xpid.assigned.iter().map(|(_, x, _)| *x).collect();
            for (id, xid, pid, fallback) in assign(&wins, &taken, &xs, by_class) {
                wm.xpid.assigned.push((id, xid, fallback));
                if let Some(w) = wm.wins.iter_mut().find(|w| w.id == id) {
                    if w.pid != pid {
                        w.pid = pid;
                        if w.placed {
                            wm.windows_dirty.insert(id);
                            crate::proto::changed(wm);
                        }
                    }
                }
            }
        }
        Err(e) => eprintln!("luneo-wm: X pids: {e}"),
    }
    release(wm, seq);
    if std::mem::take(&mut wm.xpid.again) {
        start(wm);
    }
}

/// The app pid of an X window matched by title (a class-only match may be another window's).
pub fn matched_pid(wm: &Wm, id: u32) -> Option<i32> {
    if !wm.xpid.assigned.iter().any(|(w, _, by_class)| *w == id && !*by_class) {
        return None;
    }
    wm.win(id).map(|w| w.pid).filter(|p| *p > 0)
}

/// Waiting X windows the query `seq` (or an earlier one) answered are placed, with or without
/// their pid; `u64::MAX`: all of them (the hold or the query timed out).
fn release(wm: &mut Wm, seq: u64) {
    let (go, stay): (Vec<_>, Vec<_>) = std::mem::take(&mut wm.xpid.waiting).into_iter().partition(|(_, by)| *by <= seq);
    wm.xpid.waiting = stay;
    if wm.xpid.waiting.is_empty() {
        if let Some(t) = wm.xpid.hold.take() {
            wm.handle.remove(t);
        }
    }
    for (id, _) in go {
        // A virtual output may claim it by its app's pid (A-13): it never reaches the screens.
        if let Some(window) = wm.win(id).filter(|w| !w.placed).map(|w| w.window.clone()) {
            if crate::vout::claim(wm, &window) {
                continue;
            }
        }
        wm.first_place(id);
        // Renamed while it waited (names_changed skips unplaced windows): unmatched, it is asked
        // about again with its new title.
        if !wm.xpid.assigned.iter().any(|(w, ..)| *w == id) {
            renamed(wm, id);
        }
    }
}

/// Which X window each unmatched window is: (window id, xid, pid, by class alone). `wins` in
/// creation order, `taken` the X windows other windows have; `by_class`: the class-only fallback
/// is allowed (no other unmatched toplevel could own the X window).
pub fn assign(wins: &[(u32, String, String)], taken: &[u32], xs: &[XWin], by_class: bool) -> Vec<(u32, u32, i32, bool)> {
    let mut used: Vec<u32> = taken.to_vec();
    let mut out = Vec::new();
    // Title matches first, for every window: a class-only match must not take another's X window.
    let mut rest = Vec::new();
    for (id, app_id, title) in wins {
        let free = |x: &&XWin| {
            !used.contains(&x.xid)
                && x.pid > 0
                && (x.class.eq_ignore_ascii_case(app_id) || x.instance.eq_ignore_ascii_case(app_id))
        };
        match xs.iter().filter(free).find(|x| x.title == *title) {
            Some(x) => {
                used.push(x.xid);
                out.push((*id, x.xid, x.pid, false));
            }
            None => rest.push((*id, app_id)),
        }
    }
    if !by_class {
        return out;
    }
    for (id, app_id) in rest {
        let mut c = xs.iter().filter(|x| {
            !used.contains(&x.xid)
                && x.pid > 0
                && (x.class.eq_ignore_ascii_case(app_id) || x.instance.eq_ignore_ascii_case(app_id))
        });
        if let (Some(x), None) = (c.next(), c.next()) {
            used.push(x.xid);
            out.push((id, x.xid, x.pid, true));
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
        let got = assign(&[w(1, "XTerm", "htop"), w(2, "XEyes", "xeyes")], &[], &xs, true);
        assert_eq!(got, vec![(1, 12, 300, false), (2, 11, 200, false)]);
    }

    #[test]
    fn same_titles_go_in_map_order_and_each_x_window_once() {
        let xs = [x(10, "XTerm", "xterm", 100), x(11, "XTerm", "xterm", 101)];
        let both = assign(&[w(1, "XTerm", "xterm"), w(2, "XTerm", "xterm")], &[], &xs, true);
        assert_eq!(both, vec![(1, 10, 100, false), (2, 11, 101, false)]);
        // The first one was matched before: the new window takes the other.
        assert_eq!(assign(&[w(2, "XTerm", "xterm")], &[10], &xs, true), vec![(2, 11, 101, false)]);
    }

    #[test]
    fn without_a_title_match_only_a_single_free_window_of_the_class() {
        let xs = [x(10, "Gimp", "GNU Image", 100)];
        assert_eq!(assign(&[w(1, "Gimp", "")], &[], &xs, true), vec![(1, 10, 100, true)]);
        let two = [x(10, "XTerm", "a", 100), x(11, "XTerm", "b", 101)];
        assert_eq!(assign(&[w(1, "XTerm", "c")], &[], &two, true), vec![]);
        // Instance name as app id, case aside; no pid: no match.
        assert_eq!(assign(&[w(1, "xterm", "a")], &[], &two, true), vec![(1, 10, 100, false)]);
        assert_eq!(assign(&[w(1, "XTerm", "a")], &[], &[x(10, "XTerm", "a", 0)], true), vec![]);
    }

    /// A-11 re-review: a window is asked again only with tries left and a new title (a class-only
    /// match stays assigned otherwise; a window renamed while held is asked with its new title).
    #[test]
    fn a_window_is_asked_again_only_with_a_new_title_and_tries_left() {
        let tries = vec![(1, 1, "xterm".to_string()), (2, super::TRIES, "a".to_string())];
        assert!(super::may_ask(&tries, 3, ""), "never asked");
        assert!(!super::may_ask(&tries, 1, "xterm"), "same title");
        assert!(super::may_ask(&tries, 1, "vim"), "renamed (also while held)");
        assert!(!super::may_ask(&tries, 2, "b"), "tries used up");
    }

    /// A-11 review: the class fallback must not hand a window a sibling's X window.
    #[test]
    fn the_class_fallback_leaves_x_windows_of_others_alone() {
        let xs = [x(10, "Gimp", "Toolbox", 100), x(11, "Gimp", "Image", 101)];
        // Window 2's title match comes first, even though window 1 is older: 1 takes the rest.
        let got = assign(&[w(1, "Gimp", ""), w(2, "Gimp", "Toolbox")], &[], &xs, true);
        assert_eq!(got, vec![(2, 10, 100, false), (1, 11, 101, true)]);
        // Another satellite toplevel isn't named yet (it may own the X window): no fallback.
        assert_eq!(assign(&[w(1, "Gimp", "")], &[10], &xs, false), vec![]);
    }
}
