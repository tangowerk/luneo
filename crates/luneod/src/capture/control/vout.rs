//! Agent input on luneo-wm test monitors (virtual outputs, B-12).
//!
//! A virtual output has a seat of its own: the pointer tools move it through a virtual pointer
//! created with the output's wl_output (it moves that seat, never the person's pointer), and keys
//! go through a virtual keyboard of its own that luneo-wm routes to that seat
//! (luneo_wm_v1 v11 route_virtual_keyboard). Nothing is borrowed from the person: no pause while
//! they work, no pointer or focus to give back. Only the asking connection's own test monitor.
//!
//! The rule throughout: test input never falls back to the person's seat. A drag stays on its test
//! monitor's pointer; a test keyboard is used only after a roundtrip showed luneo-wm still has the
//! output after the route (the protocol has no route ack: a route luneo-wm ignored would leave the
//! keyboard on the person's seat).

use super::*;

/// A test monitor's virtual keyboard.
pub(in crate::capture) struct TestKb {
    pub(super) kb: ZwpVirtualKeyboardV1,
    /// The keymap last sent.
    pub(super) map: String,
    /// The route was followed by a roundtrip with the output still there.
    ready: bool,
}

pub(in crate::capture) type KbDone = Box<dyn FnOnce(&mut App, Result<(), String>)>;

/// The luneo-wm test monitor a call's input goes to (None: the person's screens, the usual way).
/// Keys: `output` names it. Pointer: the point lies on it (a drag: both ends on the same one).
/// Holding keys or buttons there is refused (only whole presses, clicks and drags).
pub(super) fn target(app: &App, client: Option<u64>, tool: &str, a: &In) -> Result<Option<String>, String> {
    let on = |(x, y): (f64, f64)| super::super::testwm::outs(app).into_iter().find(|o| o.contains(x, y)).map(|o| o.name);
    let name = match tool {
        KEY | TYPE | KEY_DOWN => match a.output.as_deref().filter(|o| super::super::testwm::is_virtual(app, o)) {
            Some(o) if a.window.is_none() => Some(o.to_string()),
            Some(_) => return Err("window and a test monitor output don't go together: its windows aren't listed".into()),
            None => None,
        },
        DRAG => match xy(a) {
            Ok((x, y)) => {
                let from = on(point(app, a, x, y)?);
                let to = match (a.to_x, a.to_y) {
                    (Some(tx), Some(ty)) => on(point(app, a, tx, ty)?),
                    _ => from.clone(),
                };
                same_monitor(from, to)?
            }
            Err(_) => None,
        },
        CLICK | MOVE | SCROLL | MOUSE_DOWN => match xy(a) {
            Ok((x, y)) => on(point(app, a, x, y)?),
            Err(_) => None,
        },
        _ => None,
    };
    let Some(name) = name else { return Ok(None) };
    own(app, client, &name)?;
    if matches!(tool, KEY_DOWN | MOUSE_DOWN) || (tool == KEY && a.hold_ms.is_some()) {
        return Err(format!("{name}: holding keys or buttons isn't supported on a luneo-wm test monitor (press, click, drag and type work)"));
    }
    if tool == DRAG && a.mods.as_deref().is_some_and(|m| !m.trim().is_empty()) {
        return Err(format!("{name}: a drag with modifiers isn't supported on a luneo-wm test monitor"));
    }
    if tool == MOVE && a.path.as_ref().is_some_and(|p| !p.is_empty()) {
        return Err(format!("{name}: path isn't supported on a luneo-wm test monitor"));
    }
    Ok(Some(name))
}

/// A drag's test monitor: both ends on the same one, or neither on one.
fn same_monitor(from: Option<String>, to: Option<String>) -> Result<Option<String>, String> {
    match (from, to) {
        (None, None) => Ok(None),
        (Some(a), Some(b)) if a == b => Ok(Some(a)),
        _ => Err("a drag on a test monitor must start and end on that test monitor".into()),
    }
}

/// `name` is connection `client`'s own test monitor (never another agent's or a script's).
pub(super) fn own(app: &App, client: Option<u64>, name: &str) -> Result<(), String> {
    if owns(&app.cap.testmon.mons, client, name) {
        Ok(())
    } else {
        Err(format!("{name} is not your test monitor (test_monitor create makes yours)"))
    }
}

fn owns(mons: &[super::super::testmon::Mon], client: Option<u64>, name: &str) -> bool {
    client.is_some_and(|c| mons.iter().any(|m| m.name == name && !m.held && m.owner == Some(c)))
}

/// The connection still has its grant and its test monitor (checked again before anything that
/// runs later).
fn still(app: &App, client: Option<u64>, out: &str) -> Result<(), String> {
    if !client.is_some_and(|c| app.cap.agent.grants.contains_key(&c)) {
        return Err("not done: the user stopped the agents".into());
    }
    own(app, client, out)
}

/// Runs an input tool on test monitor `out`.
pub(super) fn go(app: &mut App, client: Option<u64>, tool: &str, a: In, out: String, reply: Reply) {
    if let Err(e) = ready(app, false) {
        return reply(app, Err(e));
    }
    // The person took the monitor over in its mirror: reading works, input waits for the hand-back.
    if super::super::preview::taken(app, &out) {
        return reply(
            app,
            Err(format!("the user has control of test monitor {out} (they took it over in its mirror): wait until they hand it back; screenshots still work")),
        );
    }
    app.cap.ctl.actions += 1;
    app.cap.ctl.on_test = true;
    let keys = matches!(tool, KEY | TYPE) || (tool == CLICK && a.mods.as_deref().is_some_and(|m| !m.trim().is_empty()));
    if !keys {
        return run(app, tool, a, out, reply);
    }
    let tool = tool.to_string();
    let o = out.clone();
    ensure_kb(
        app,
        &o,
        Box::new(move |app: &mut App, r| match r.and_then(|()| still(app, client, &out)) {
            Ok(()) => run_keys(app, client, &tool, a, out, reply),
            Err(e) => reply(app, Err(e)),
        }),
    );
}

fn run(app: &mut App, tool: &str, a: In, out: String, reply: Reply) {
    if tool == DRAG {
        return drag(app, a, Some(out), reply);
    }
    // The shared pointer tools move through move_to: pinned to this test monitor's pointer.
    app.cap.ctl.pin = Some(out);
    let r = match tool {
        MOVE => mouse_move(app, &a),
        SCROLL => scroll(app, &a),
        CLICK => click(app, &a),
        _ => Err(format!("{tool} doesn't work on a luneo-wm test monitor")),
    };
    app.cap.ctl.pin = None;
    match r {
        Ok((text, after)) => finish(app, &a, text, after, reply),
        Err(e) => reply(app, Err(e)),
    }
}

/// Key tools (and a click with modifiers) once the test monitor's keyboard is ready.
fn run_keys(app: &mut App, client: Option<u64>, tool: &str, a: In, out: String, reply: Reply) {
    if tool == TYPE && a.submit == Some(true) {
        let (text, after) = match with_kb(app, &out, |app| type_text(app, &a)) {
            Ok(r) => r,
            Err(e) => return reply(app, Err(e)),
        };
        later(app, Duration::from_millis(150), move |app| {
            if let Err(e) = still(app, client, &out) {
                return reply(app, Err(e));
            }
            match with_kb(app, &out, |app| send_keys(app, &[(Vec::new(), xkb::Keysym::Return)])) {
                Ok(()) => finish(app, &a, format!("{text}, then pressed Return"), after, reply),
                Err(e) => reply(app, Err(e)),
            }
        });
        return;
    }
    let r = match tool {
        CLICK => with_kb(app, &out, |app| click(app, &a)),
        KEY => with_kb(app, &out, |app| keys(app, &a)),
        TYPE => with_kb(app, &out, |app| type_text(app, &a)),
        _ => Err(format!("{tool} doesn't work on a luneo-wm test monitor")),
    };
    match r {
        Ok((text, after)) => finish(app, &a, text, after, reply),
        Err(e) => reply(app, Err(e)),
    }
}

/// Runs `f` with the keyboard tools typing into test monitor `out`.
fn with_kb<T>(app: &mut App, out: &str, f: impl FnOnce(&mut App) -> T) -> T {
    let before = app.cap.ctl.kb_to.replace(out.to_string());
    let r = f(app);
    app.cap.ctl.kb_to = before;
    r
}

/// Makes test monitor `out`'s keyboard ready (once): created only while luneo-wm has the
/// output, routed, then used after a roundtrip that still finds the output.
fn ensure_kb(app: &mut App, out: &str, done: KbDone) {
    if let Some(t) = app.cap.ctl.test_kbs.get(out) {
        if t.ready {
            return done(app, Ok(()));
        }
        app.cap.ctl.kb_wait.push((out.to_string(), done));
        return;
    }
    if super::super::testwm::out(app, out).is_none() {
        return done(app, Err(format!("luneo-wm has no output {out} (yet): try again in a moment")));
    }
    let Some(wm) = app.core.wm.wm.clone().filter(|w| w.version() >= 11) else {
        return done(app, Err("luneo-wm routes no virtual keyboard to a test monitor (needs luneo_wm_v1 v11)".into()));
    };
    let Some(mgr) = app.cap.ctl.kb_mgr.clone() else { return done(app, Err("the compositor offers no virtual keyboard".into())) };
    let Some(seat) = app.seat().cloned() else { return done(app, Err("no seat".into())) };
    let kb = mgr.create_virtual_keyboard(&seat, &app.qh(), GlobalData);
    // Before any key: from the first one on, its keys reach only that output's seat.
    wm.route_virtual_keyboard(kb.id().protocol_id(), out.to_string());
    app.cap.ctl.test_kbs.insert(out.to_string(), TestKb { kb, map: String::new(), ready: false });
    app.cap.ctl.kb_wait.push((out.to_string(), done));
    app.sync_display(KbSync(out.to_string()));
    app.flush_wayland();
}

/// The roundtrip after a test keyboard's route.
struct KbSync(String);

impl Dispatch2<wayland_client::protocol::wl_callback::WlCallback, App> for KbSync {
    fn event(
        &self,
        app: &mut App,
        _: &wayland_client::protocol::wl_callback::WlCallback,
        event: wayland_client::protocol::wl_callback::Event,
        _: &Connection,
        _: &QueueHandle<App>,
    ) {
        if let wayland_client::protocol::wl_callback::Event::Done { .. } = event {
            synced(app, &self.0);
        }
    }
}

fn synced(app: &mut App, out: &str) {
    let alive = super::super::testwm::out(app, out).is_some() && app.cap.testmon.mons.iter().any(|m| m.name == out);
    match app.cap.ctl.test_kbs.get_mut(out) {
        Some(t) if alive => t.ready = true,
        // Gone meanwhile: the route may have been ignored, so the keyboard is never used.
        _ => return forget(app, out),
    }
    for (_, done) in take_waiting(app, out) {
        done(app, Ok(()));
    }
}

fn take_waiting(app: &mut App, out: &str) -> Vec<(String, KbDone)> {
    let (mine, rest) = std::mem::take(&mut app.cap.ctl.kb_wait).into_iter().partition(|(o, _)| o == out);
    app.cap.ctl.kb_wait = rest;
    mine
}

/// Test monitor `out`'s keyboard, only when ready.
pub(super) fn ready_kb<'a>(app: &'a mut App, out: &str) -> Result<&'a mut TestKb, String> {
    app.cap.ctl.test_kbs.get_mut(out).filter(|t| t.ready).ok_or_else(|| format!("the keyboard of test monitor {out} isn't ready"))
}

/// Test monitor `out` is gone: its pointer and keyboard go too (a later output of that name
/// gets new ones), calls waiting for its keyboard fail.
pub fn forget(app: &mut App, out: &str) {
    let c = &mut app.cap.ctl;
    if let Some(p) = c.ptrs.remove(out) {
        p.destroy();
    }
    if let Some(t) = c.test_kbs.remove(out) {
        t.kb.destroy();
    }
    for (_, done) in take_waiting(app, out) {
        done(app, Err(format!("test monitor {out} is gone")));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::testmon::Mon;

    #[test]
    fn a_drag_stays_on_one_test_monitor() {
        let t = |s: &str| Some(s.to_string());
        assert_eq!(same_monitor(None, None), Ok(None));
        assert_eq!(same_monitor(t("LUNEO-TEST-1"), t("LUNEO-TEST-1")), Ok(t("LUNEO-TEST-1")));
        assert!(same_monitor(t("LUNEO-TEST-1"), None).is_err());
        assert!(same_monitor(None, t("LUNEO-TEST-1")).is_err());
        assert!(same_monitor(t("LUNEO-TEST-1"), t("LUNEO-TEST-2")).is_err());
    }

    #[test]
    fn only_the_owning_connection_reaches_a_test_monitor() {
        let mons = vec![
            Mon::new("LUNEO-TEST-1".into(), 7, "a".into(), (800, 600, 1.0, 0), false),
            Mon::new("LUNEO-TEST-i1".into(), 9, "script".into(), (800, 600, 1.0, 0), true),
        ];
        assert!(owns(&mons, Some(7), "LUNEO-TEST-1"));
        assert!(!owns(&mons, Some(8), "LUNEO-TEST-1"));
        assert!(!owns(&mons, None, "LUNEO-TEST-1"));
        // A script's held output takes no agent input, not even from its own connection.
        assert!(!owns(&mons, Some(9), "LUNEO-TEST-i1"));
        assert!(!owns(&mons, Some(7), "LUNEO-TEST-2"));
    }

    #[test]
    fn a_released_button_never_crosses_seats() {
        let mut ptrs = HashMap::new();
        ptrs.insert("DP-2".to_string(), 1);
        ptrs.insert("LUNEO-TEST-1".to_string(), 2);
        // A test monitor's press: its own pointer or nothing.
        assert_eq!(release_ptr(&ptrs, "LUNEO-TEST-1", true), Some(2));
        assert_eq!(release_ptr(&ptrs, "LUNEO-TEST-2", true), None);
        // A person's press: theirs, never a test monitor's.
        assert_eq!(release_ptr(&ptrs, "eDP-1", false), Some(1));
        ptrs.remove("DP-2");
        assert_eq!(release_ptr(&ptrs, "eDP-1", false), None);
    }
}

// ---------------------------------------------------------------------------------------------
// The person's input through a lane's mirror window (B-196 step 2): the same test seat as the
// agent's tools, raw events instead of whole clicks.

/// Moves test monitor `out`'s pointer to (`fx`, `fy`), fractions of its width and height.
pub(crate) fn mirror_motion(app: &mut App, out: &str, fx: f64, fy: f64) -> Result<(), String> {
    let o = super::super::testwm::out(app, out).ok_or_else(|| format!("no test monitor {out}"))?;
    let p = ptr(app, out)?;
    let (ew, eh) = ((o.w * o.scale).round().max(1.0) as u32, (o.h * o.scale).round().max(1.0) as u32);
    let px = ((fx.clamp(0.0, 1.0) * ew as f64) as u32).min(ew - 1);
    let py = ((fy.clamp(0.0, 1.0) * eh as f64) as u32).min(eh - 1);
    p.motion_absolute(now_ms(), px, py, ew, eh);
    p.frame();
    Ok(())
}

/// Presses or releases a button (evdev code) on test monitor `out`'s pointer.
pub(crate) fn mirror_button(app: &mut App, out: &str, button: u32, down: bool) -> Result<(), String> {
    let p = ptr(app, out)?;
    press(&p, now_ms(), button, down);
    Ok(())
}

/// Scrolls on test monitor `out`: `v120` in wheel notches × 120 (vertical), or touchpad px.
pub(crate) fn mirror_scroll(app: &mut App, out: &str, vertical: bool, v120: i32, px: f64) -> Result<(), String> {
    let p = ptr(app, out)?;
    let axis = if vertical { wl_pointer::Axis::VerticalScroll } else { wl_pointer::Axis::HorizontalScroll };
    let t = now_ms();
    if v120 != 0 {
        p.axis_source(wl_pointer::AxisSource::Wheel);
        p.axis_discrete(t, axis, 15.0 * v120 as f64 / 120.0, v120 / 120);
    } else {
        p.axis_source(wl_pointer::AxisSource::Finger);
        p.axis(t, axis, px);
    }
    p.frame();
    Ok(())
}

/// Makes test monitor `out`'s keyboard ready ahead of the person's first key.
pub(crate) fn mirror_prepare_kb(app: &mut App, out: &str) {
    ensure_kb(app, out, Box::new(|_, r| {
        if let Err(e) = r {
            eprintln!("luneod: mirror keyboard: {e}");
        }
    }));
}

/// A key of the person's keyboard (evdev code, their keymap) on test monitor `out`.
pub(crate) fn mirror_key(app: &mut App, out: &str, keymap: &str, code: u32, down: bool) -> Result<(), String> {
    let t = ready_kb(app, out)?;
    if t.map != keymap {
        let fd = keymap_fd(keymap)?;
        t.kb.keymap(1 /* xkb_v1 */, fd.as_fd(), keymap.len() as u32 + 1);
        t.map = keymap.to_string();
    }
    t.kb.key(now_ms(), code, down as u32);
    Ok(())
}

/// The person's modifier state on test monitor `out`'s keyboard.
pub(crate) fn mirror_mods(app: &mut App, out: &str, (dep, lat, lock, group): (u32, u32, u32, u32)) -> Result<(), String> {
    let t = ready_kb(app, out)?;
    if t.map.is_empty() {
        return Ok(());
    }
    t.kb.modifiers(dep, lat, lock, group);
    Ok(())
}
