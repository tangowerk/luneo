//! The session: power, lock, idle, zoom, undo, clipboard, drives: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "desktop.zoom",
        class: Class::ReadOnly,
        summary: "Zoom the screen around the pointer: step in, out ([desktop] zoom_step) or reset",
        schema: schema::<ZoomParams>,
        run: desktop_zoom,
        guest: true,
    },
    Def {
        name: "desktop.latency",
        class: Class::ReadOnly,
        summary: "What the person waited for (B-197): luneo-wm's latency counters, input to screen per second (last 60 s) and per minute (last hour), late frames, hold timeouts, bind round trips, the worst apps of the hour. Each call also asks luneo-wm for fresh numbers: `age_ms` says how old these are (call again for fresh ones)",
        schema: schema::<Empty>,
        run: desktop_latency,
        guest: true,
    },
    Def {
        name: "desktop.undo",
        class: Class::ReadOnly,
        summary: "Undo the newest undoable step, like the user's Super+Ctrl+Z (`luneo undo`); an agent may only undo its own steps: refused when the newest step is the user's or another agent's",
        schema: schema::<Empty>,
        run: desktop_undo,
        guest: true,
    },
    Def {
        name: "drive.eject",
        class: Class::ReadOnly,
        summary: "Unmount a removable drive and power it off (drive = device, label or mount point; default: the last mounted)",
        schema: schema::<DriveParams>,
        run: drive_eject,
        guest: false,
    },
    Def {
        name: "desktop.key",
        class: Class::ReadOnly,
        summary: "Universal copy/paste: send Ctrl+C/V/X/A to the focused window (Ctrl+Shift+C/V in terminals); what = copy, paste, cut or all",
        schema: schema::<UniversalParams>,
        run: desktop_key,
        guest: true,
    },
    Def {
        name: "lock",
        class: Class::ReadOnly,
        summary: "Lock the screen (unlock with password or fingerprint)",
        schema: schema::<Empty>,
        run: lock_screen,
        guest: false,
    },
    Def {
        name: "idle.stay_awake",
        class: Class::Reversible,
        summary: "Stay awake on/off (absent: toggle): no idle lock or suspend while on",
        schema: schema::<NotifyDndParams>,
        run: stay_awake,
        guest: false,
    },
    Def {
        name: "screensaver.show",
        class: Class::ReadOnly,
        summary: "Show the screensaver now; the next input ends it, or `seconds` (default: until input)",
        schema: schema::<SaverParams>,
        run: screensaver_show,
        guest: true, // The guest's config file (LUNEO_CONFIG).
    },
    Def {
        name: "clipboard.clear",
        class: Class::Irreversible,
        summary: "Delete the clipboard history",
        schema: schema::<Empty>,
        run: clipboard_clear,
        guest: true,
    },
    Def {
        name: "system.suspend",
        class: Class::ReadOnly,
        summary: "Suspend (sleep); the screen locks first",
        schema: schema::<Empty>,
        run: sys_suspend,
        guest: false,
    },
    Def {
        name: "system.hibernate",
        class: Class::ReadOnly,
        summary: "Hibernate (save the session to disk and power off)",
        schema: schema::<Empty>,
        run: sys_hibernate,
        guest: false,
    },
    Def {
        name: "system.logout",
        class: Class::Irreversible,
        summary: "Log out (ends the session, closes every app)",
        schema: schema::<Empty>,
        run: sys_logout,
        guest: false,
    },
    Def {
        name: "system.restart_wm",
        class: Class::Irreversible,
        summary: "Restart luneo-wm and luneod without logging out (closes every app)",
        schema: schema::<Empty>,
        run: sys_restart_wm,
        guest: false,
    },
    Def {
        name: "system.reboot",
        class: Class::Irreversible,
        summary: "Restart the computer",
        schema: schema::<Empty>,
        run: sys_reboot,
        guest: false,
    },
    Def {
        name: "system.shutdown",
        class: Class::Irreversible,
        summary: "Shut down the computer",
        schema: schema::<Empty>,
        run: sys_shutdown,
        guest: false,
    },
];

pub(super) fn desktop_latency(app: &mut App, p: Json, _dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let asked = crate::wmc::ask_latency(app);
    let part = |i: usize| -> (Json, Option<u128>) {
        match &app.core.wm.latency[i] {
            Some((t, d)) => (serde_json::from_str(d).unwrap_or(Json::Null), Some(t.elapsed().as_millis())),
            None => (Json::Null, None),
        }
    };
    let (secs, age) = part(0);
    let (mins, _) = part(1);
    let (apps, _) = part(2);
    let effect = match (asked, age) {
        (false, _) => "luneo-wm has no latency counters (needs luneo_wm_v1 v26)".to_string(),
        (true, None) => "asked luneo-wm: call again for the numbers".to_string(),
        (true, Some(a)) => format!("latency counters, {a} ms old"),
    };
    let state = serde_json::json!({ "age_ms": age, "secs": secs, "mins": mins, "apps": apps,
        "format": "bucket [answered inputs, avg, median, max, frames, late frames, hold timeouts, bind round trips, slowest bind]; app [id, inputs, avg, max, hold timeouts]; times in 0.1 ms" });
    Ok(Outcome { effect, inverse: None, key: None, state })
}

pub(super) fn desktop_undo(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let me = app.core.journal.origin().map(String::from);
    let last = app.core.journal.last().ok_or_else(|| Error::new(code::NOTHING_TO_UNDO, "nothing to undo"))?;
    if let Some(me) = &me
        && last.origin.as_deref() != Some(me.as_str())
    {
        let whose = last.origin.as_deref().map_or("the user's".to_string(), |o| format!("{o}'s"));
        return Err(Error::new(code::INVALID_PARAMS, format!("not done: the newest step ({}) is {whose}, not yours", last.action.name)));
    }
    let r = undo(app, dry)?;
    Ok(Outcome { effect: format!("undone: {}", r.effect), inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct SaverParams {
    /// Hide it again after this many seconds (1..=600); absent: until the next input.
    seconds: Option<u32>,
}

pub(super) fn screensaver_show(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: SaverParams = params(p)?;
    if app.core.lock.state != crate::lock::State::Unlocked {
        return Err(Error::new(code::UNAVAILABLE, "the screen is locked"));
    }
    let secs = p.seconds.map(|s| s.clamp(1, 600));
    if !dry {
        crate::saver::show(app);
        if let Some(s) = secs {
            crate::saver::hide_after(app, std::time::Duration::from_secs(s as u64));
        }
    }
    let effect = match secs {
        Some(s) => format!("screensaver shown for {s} s (any input ends it sooner)"),
        None => "screensaver shown until the next input".into(),
    };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct DriveParams {
    /// Device (/dev/sdb1), label or mount point; empty: the last mounted drive.
    #[serde(default)]
    drive: String,
}

pub(super) fn drive_eject(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: DriveParams = params(p)?;
    let effect = crate::drives::eject(app, &p.drive, dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ZoomParams {
    /// in, out, reset, or pan (keep the factor, move the view to x, y).
    step: String,
    /// Global logical point to centre the zoomed view on (moves the pointer; the view follows
    /// the pointer). Default: around the pointer.
    #[serde(default)]
    x: Option<f64>,
    #[serde(default)]
    y: Option<f64>,
    /// How long the view glides to x, y (default 450 ms, at most 5000; 0 jumps); the answer comes at once.
    #[serde(default)]
    duration_ms: Option<f64>,
    /// true (default): x, y in the middle of the view. The camera follows the pointer, which
    /// sits at the same relative spot of the view as of the monitor: near an edge it ends at
    /// that edge, far from x, y. false: the pointer goes onto x, y and the view shows that point
    /// where the camera puts it (x, y stays visible, not centred) – better in a video.
    #[serde(default)]
    centre: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct UniversalParams {
    /// copy, paste, cut or all.
    what: String,
}

pub(super) fn desktop_zoom(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ZoomParams = params(p)?;
    let at = p.x.zip(p.y);
    let effect = if dry { format!("zoom {}", p.step) } else { crate::desktop::zoom(app, &p.step, at, p.duration_ms, p.centre.unwrap_or(true)).map_err(failed)? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn desktop_key(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: UniversalParams = params(p)?;
    let effect = if dry { p.what.clone() } else { crate::desktop::universal(app, &p.what).map_err(failed)? };
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn lock_screen(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        crate::lock::lock(app).map_err(failed)?;
    }
    Ok(Outcome { effect: "screen locked".into(), inverse: None, key: None, state: Json::Null })
}

pub(super) fn clipboard_clear(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let n = app.clip.entries().len();
    if !dry {
        app.clip.clear();
    }
    Ok(Outcome { effect: format!("delete {n} clipboard entries"), inverse: None, key: None, state: Json::Null })
}

pub(super) fn sys_suspend(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "suspend", "Suspend")
}

pub(super) fn sys_hibernate(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    if crate::lock::can(app, "CanHibernate").is_some_and(|c| c == "na" || c == "no") {
        return Err(Error::new(code::UNAVAILABLE, "hibernation is not set up (no resume device or swap)"));
    }
    power(app, p, dry, "hibernate", "Hibernate")
}

pub(super) fn sys_reboot(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "reboot", "Reboot")
}

pub(super) fn sys_shutdown(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    power(app, p, dry, "shut down", "PowerOff")
}

pub(super) fn sys_logout(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    if !dry {
        if spawn::uwsm() {
            spawn::spawn(app, &["uwsm".into(), "stop".into()], None).map_err(failed)?;
        } else {
            crate::lock::terminate_session(app).map_err(failed)?;
        }
    }
    Ok(Outcome { effect: "log out".into(), inverse: None, key: None, state: Json::Null })
}

/// Ends the luneo session and starts it again in the same login session: luneo-session (contrib/
/// session) sees its marker when luneo-wm ends and starts luneo-wm again, no greeter in between.
pub(super) fn sys_restart_wm(_app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let _: Empty = params(p)?;
    let active = crate::spawn::command("systemctl")
        .args(["--user", "-q", "is-active", "luneo-wm.service"])
        .status()
        .is_ok_and(|s| s.success());
    if !active {
        return Err(Error::new(code::UNAVAILABLE, "luneo-wm doesn't run as luneo-wm.service (started by luneo-session)"));
    }
    if !dry {
        let dir = std::env::var_os("XDG_RUNTIME_DIR").ok_or_else(|| failed("no XDG_RUNTIME_DIR"))?;
        std::fs::write(std::path::Path::new(&dir).join("luneo-session-restart"), b"").map_err(|e| failed(e.to_string()))?;
        luneo_proto::session::hold_lid_switch(|p| crate::spawn::command(p));
        crate::spawn::command("systemctl")
            .args(["--user", "--no-block", "stop", "luneo-wm.service"])
            .status()
            .map_err(|e| failed(e.to_string()))?;
    }
    Ok(Outcome { effect: "restart luneo-wm (closes every app)".into(), inverse: None, key: None, state: Json::Null })
}
