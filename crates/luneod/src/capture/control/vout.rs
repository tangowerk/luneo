//! Agent input on luneo-wm test monitors (virtual outputs, B-12).
//!
//! A virtual output has a seat of its own: the pointer tools move it through a virtual pointer
//! created with the output's wl_output (it moves that seat, never the person's pointer), and keys
//! go through a virtual keyboard of its own that luneo-wm routes to that seat
//! (luneo_wm_v1 v11 route_virtual_keyboard). Nothing is borrowed from the person: no pause while
//! they work, no pointer or focus to give back. Only the calling agent's own test monitor.

use super::*;

/// The luneo-wm test monitor a call's input goes to (None: the person's screens, the usual way).
/// Keys: `output` names it. Pointer: the point lies on it. Holding keys or buttons there is
/// refused (only whole presses and clicks).
pub(super) fn target(app: &App, tool: &str, a: &In) -> Result<Option<String>, String> {
    if !crate::wmc::on(app) {
        return Ok(None);
    }
    let name = match tool {
        KEY | TYPE | KEY_DOWN => match a.output.as_deref().filter(|o| super::super::testwm::is_virtual(app, o)) {
            Some(o) if a.window.is_none() => Some(o.to_string()),
            Some(_) => return Err("window and a test monitor output don't go together: its windows aren't listed".into()),
            None => None,
        },
        CLICK | MOVE | SCROLL | DRAG | MOUSE_DOWN => match xy(a) {
            Ok((x, y)) => {
                let (gx, gy) = point(app, a, x, y)?;
                super::super::testwm::outs(app).into_iter().find(|o| o.contains(gx, gy)).map(|o| o.name)
            }
            Err(_) => None,
        },
        _ => None,
    };
    let Some(name) = name else { return Ok(None) };
    own(app, &name)?;
    if matches!(tool, KEY_DOWN | MOUSE_DOWN) || (tool == KEY && a.hold_ms.is_some()) {
        return Err(format!("{name}: holding keys or buttons isn't supported on a luneo-wm test monitor (press, click, drag and type work)"));
    }
    if tool == DRAG && a.mods.as_deref().is_some_and(|m| !m.trim().is_empty()) {
        return Err(format!("{name}: a drag with modifiers isn't supported on a luneo-wm test monitor"));
    }
    Ok(Some(name))
}

/// `name` is the calling agent's own test monitor (never another agent's or a script's).
pub(super) fn own(app: &App, name: &str) -> Result<(), String> {
    let mine = app.cap.ctl.caller.and_then(|c| super::super::testmon::of_client(app, c)).is_some_and(|m| m.name == name);
    if mine { Ok(()) } else { Err(format!("{name} is not your test monitor (test_monitor create makes yours)")) }
}

/// Runs an input tool on test monitor `out`.
pub(super) fn go(app: &mut App, tool: &str, a: In, out: String, reply: Reply) {
    if let Err(e) = ready(app, false) {
        return reply(app, Err(e));
    }
    app.cap.ctl.actions += 1;
    app.cap.ctl.on_test = true;
    if tool == TYPE && a.submit == Some(true) {
        let r = with_kb(app, &out, |app| type_text(app, &a));
        let (text, after) = match r {
            Ok(r) => r,
            Err(e) => return reply(app, Err(e)),
        };
        later(app, Duration::from_millis(150), move |app| {
            if app.cap.agent.grants.is_empty() {
                return reply(app, Err("not done: the user stopped the agents".into()));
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
        MOVE => mouse_move(app, &a),
        SCROLL => scroll(app, &a),
        KEY => with_kb(app, &out, |app| keys(app, &a)),
        TYPE => with_kb(app, &out, |app| type_text(app, &a)),
        DRAG => return drag(app, a, reply),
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

/// The virtual keyboard of test monitor `out`, routed to its seat.
pub(super) fn keyboard(app: &mut App, out: &str) -> Result<(ZwpVirtualKeyboardV1, bool), String> {
    if let Some((kb, _)) = app.cap.ctl.test_kbs.get(out) {
        return Ok((kb.clone(), false));
    }
    if !app.cap.testmon.mons.iter().any(|m| m.name == out) {
        return Err(format!("test monitor {out} is gone"));
    }
    let wm = app.core.wm.wm.clone().filter(|w| w.version() >= 11).ok_or("luneo-wm routes no virtual keyboard to a test monitor (needs luneo_wm_v1 v11)")?;
    let mgr = app.cap.ctl.kb_mgr.clone().ok_or("the compositor offers no virtual keyboard")?;
    let seat = app.seat().cloned().ok_or("no seat")?;
    let kb = mgr.create_virtual_keyboard(&seat, &app.qh(), GlobalData);
    // Before any key: from the first one on, its keys reach only that output's seat.
    wm.route_virtual_keyboard(kb.id().protocol_id(), out.to_string());
    app.cap.ctl.test_kbs.insert(out.to_string(), (kb.clone(), String::new()));
    Ok((kb, true))
}

/// The keymap last sent to test monitor `out`'s keyboard.
pub(super) fn map_of<'a>(app: &'a mut App, out: &str) -> Option<&'a mut String> {
    app.cap.ctl.test_kbs.get_mut(out).map(|(_, m)| m)
}

/// Test monitor `out` is gone: its pointer and keyboard go too (a later output of that name
/// gets new ones).
pub fn forget(app: &mut App, out: &str) {
    let c = &mut app.cap.ctl;
    if let Some(p) = c.ptrs.remove(out) {
        p.destroy();
    }
    if let Some((kb, _)) = c.test_kbs.remove(out) {
        kb.destroy();
    }
}
