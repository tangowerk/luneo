//! Network displays (luneo_wm_v1 v24, B-183): a screen whose picture goes over the network
//! (luneo-stream, Moonlight) instead of a cable. Unlike a virtual output (vout.rs) it is a real
//! screen: in `Wm::screens` with workspaces and a camera, in the screen layout (the pointer
//! crosses over), in output events, covered by the lock; unplugging it is like pulling a cable
//! (screens::remove: its workspaces become guests elsewhere).
//!
//! - Nothing is drawn by a backend: the picture exists only as screen capture (capture.rs renders
//!   `udev::elements` of a screen into the capture client's dmabuf). A timer at the output's
//!   refresh paces it: frame callbacks for what it shows, the lock's "seen", then pending
//!   captures (`capture::rendered`, frames only after damage). It runs only while the output
//!   exists, which is only while a device streams.
//! - Its key for workspaces and `[[output]]` is `desc:luneo Network display <serial>`
//!   (screens::key_of): luneod passes the paired device's id as serial, so position and scale
//!   are kept per device. Its mode is the device's (no other modes); scale comes from the
//!   request, an `[[output]] scale` for its key wins.
//! - Only luneod may create one; they go away with remove_network_output, when luneod's
//!   luneo_wm_v1 goes, and when luneo-wm ends.

use std::time::Duration;

use smithay::output::{Mode, Output, PhysicalProperties, Scale, Subpixel};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::calloop::RegistrationToken;
use smithay::reexports::wayland_server::backend::{GlobalId, ObjectId};
use smithay::utils::Transform;

use crate::state::Wm;

/// Every network display's name starts with this.
pub const PREFIX: &str = "NET-";
/// Make and model in wl_output and output events.
pub const MAKE: &str = "luneo";
pub const MODEL: &str = "Network display";
/// At most this many at a time.
const MAX: usize = 4;
/// How long a removed output's global stays (disabled) before it is destroyed.
const GLOBAL_GRACE: Duration = Duration::from_secs(5);

pub struct NetOut {
    pub output: Output,
    global: Option<GlobalId>,
    /// None: luneo-wm itself (beam.rs). Not a null id: two of those are never equal.
    owner: Option<ObjectId>,
    timer: Option<RegistrationToken>,
}

#[derive(Default)]
pub struct NetOuts {
    pub outs: Vec<NetOut>,
}

/// Whether a create_network_output with these values may go ahead (`taken`: an output of that
/// name exists).
pub fn check(name: &str, width: i32, height: i32, refresh: i32, count: usize, taken: bool) -> Result<(), String> {
    if !name.starts_with(PREFIX) || name.len() == PREFIX.len() || name.len() > 64 {
        return Err(format!("name {name:?} must start with {PREFIX} (at most 64 bytes)"));
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c)) {
        return Err(format!("name {name:?}: only ASCII letters, digits and - _ ."));
    }
    if !(64..=8192).contains(&width) || !(64..=8192).contains(&height) {
        return Err(format!("size {width}x{height} out of 64..8192"));
    }
    if !(10_000..=360_000).contains(&refresh) {
        return Err(format!("refresh {refresh} mHz out of 10..360 Hz"));
    }
    if taken {
        return Err(format!("an output {name} exists"));
    }
    if count >= MAX {
        return Err(format!("{MAX} network displays exist already"));
    }
    Ok(())
}

/// The serial luneod passes: kept to plain characters (it ends up in config keys).
fn clean_serial(s: &str) -> String {
    s.chars().filter(|c| c.is_ascii_alphanumeric() || "-_.".contains(*c)).take(64).collect()
}

/// create_network_output from luneod.
#[allow(clippy::too_many_arguments)]
pub fn create(wm: &mut Wm, owner: ObjectId, name: &str, width: i32, height: i32, refresh: i32, scale: f64, serial: &str) {
    create_paced(wm, Some(owner), name, width, height, refresh, scale, serial, false);
}

/// `paced`: the caller calls `tick` itself. None: not created.
#[allow(clippy::too_many_arguments)]
pub fn create_paced(wm: &mut Wm, owner: Option<ObjectId>, name: &str, width: i32, height: i32, refresh: i32, scale: f64, serial: &str, paced: bool) -> Option<Output> {
    let taken = wm.screens.iter().any(|s| s.output.name() == name)
        || wm.outputs.known.iter().any(|k| k.name == name)
        || crate::vout::by_name(wm, name).is_some();
    if let Err(e) = check(name, width, height, refresh, wm.netouts.outs.len(), taken) {
        eprintln!("luneo-wm: create_network_output: {e}; ignored");
        return None;
    }
    let output = Output::new(
        name.into(),
        PhysicalProperties { size: (0, 0).into(), subpixel: Subpixel::Unknown, make: MAKE.into(), model: MODEL.into() },
    );
    crate::screens::set_serial(&output, &clean_serial(serial));
    let scale = crate::screens::output_conf(wm, &output).and_then(|c| c.scale).unwrap_or(crate::vout::scale_of(scale));
    let mode = Mode { size: (width, height).into(), refresh };
    output.change_current_state(Some(mode), Some(Transform::Normal), Some(Scale::Fractional(scale)), None);
    output.set_preferred(mode);
    let global = Some(output.create_global::<Wm>(&wm.dh));
    eprintln!("luneo-wm: network display {name} {width}x{height}@{:.2} at scale {scale}", refresh as f64 / 1000.0);
    let period = Duration::from_secs_f64(1000.0 / refresh as f64);
    let o = output.clone();
    // A receiver of luneo-beam gives the pace itself (beam.rs).
    let timer = (!paced)
        .then(|| {
            wm.handle.insert_source(Timer::from_duration(period), move |_, _, wm| {
                tick(wm, &o);
                TimeoutAction::ToDuration(period)
            })
        })
        .and_then(Result::ok);
    wm.netouts.outs.push(NetOut { output: output.clone(), global, owner, timer });
    crate::screens::add(wm, output.clone());
    publish(wm);
    Some(output)
}

/// One frame of a network display: frame callbacks, the lock's "seen", waiting captures.
pub fn tick(wm: &mut Wm, output: &Output) {
    if !wm.screens.iter().any(|s| &s.output == output) {
        return;
    }
    if wm.lock.locked {
        crate::lock::send_frames(wm, output);
        crate::lock::rendered(wm, Some(output));
    } else {
        crate::screens::send_frames(wm, output);
    }
    crate::capture::rendered(wm);
}

/// remove_network_output: only its creator may.
pub fn remove(wm: &mut Wm, owner: &ObjectId, name: &str) {
    match wm.netouts.outs.iter().position(|n| n.output.name() == name) {
        Some(i) if wm.netouts.outs[i].owner.as_ref() == Some(owner) => drop_at(wm, i),
        Some(_) => eprintln!("luneo-wm: remove_network_output {name}: another client's; ignored"),
        None => eprintln!("luneo-wm: remove_network_output: no network display {name:?}"),
    }
}

/// A network display of luneo-wm's own goes.
pub fn remove_own(wm: &mut Wm, output: &Output) {
    if let Some(i) = wm.netouts.outs.iter().position(|n| n.output == *output && n.owner.is_none()) {
        drop_at(wm, i);
    }
}

/// The network display `name` if `owner` created it.
pub fn owned(wm: &Wm, owner: &ObjectId, name: &str) -> Option<Output> {
    wm.netouts.outs.iter().find(|n| n.output.name() == name && n.owner.as_ref() == Some(owner)).map(|n| n.output.clone())
}

/// The client that created network displays went away: they all go.
pub fn client_gone(wm: &mut Wm, owner: &ObjectId) {
    while let Some(i) = wm.netouts.outs.iter().position(|n| n.owner.as_ref() == Some(owner)) {
        drop_at(wm, i);
    }
}

fn drop_at(wm: &mut Wm, i: usize) {
    let n = wm.netouts.outs.remove(i);
    eprintln!("luneo-wm: network display {} gone", n.output.name());
    crate::touch::cancel_all(wm);
    if let Some(t) = n.timer {
        wm.handle.remove(t);
    }
    crate::screens::remove(wm, &n.output);
    publish(wm);
    if let Some(g) = n.global {
        wm.dh.disable_global::<Wm>(g.clone());
        let dh = wm.dh.clone();
        let _ = wm.handle.insert_source(Timer::from_duration(GLOBAL_GRACE), move |_, _, _| {
            dh.remove_global::<Wm>(g.clone());
            TimeoutAction::Drop
        });
    }
}

/// Output events (outputs.rs) for the network displays, appended to the backend's connectors.
pub fn known(wm: &Wm) -> Vec<crate::outputs::Known> {
    wm.netouts
        .outs
        .iter()
        .map(|n| {
            let o = &n.output;
            let serial = o.user_data().get::<crate::screens::Serial>().map_or(String::new(), |s| s.0.clone());
            let m = o.current_mode();
            crate::outputs::Known {
                name: o.name(),
                description: luneo_wmconf::description(MAKE, MODEL, &serial),
                modes: crate::outputs::modes_string([], m.map(|m| (m.size.w, m.size.h, m.refresh))),
                enabled: true,
            }
        })
        .collect()
}

/// Output events again with the network displays as they are now (set_all adds them).
fn publish(wm: &mut Wm) {
    let now = wm.outputs.known.clone();
    crate::outputs::set_all(wm, now);
}

/// `[[output]]` changed: a scale given for a network display's key applies at once.
pub fn config_changed(wm: &mut Wm) {
    let outs: Vec<Output> = wm.netouts.outs.iter().map(|n| n.output.clone()).collect();
    for o in outs {
        let Some(scale) = crate::screens::output_conf(wm, &o).and_then(|c| c.scale) else { continue };
        if (o.current_scale().fractional_scale() - scale).abs() > 1e-9 {
            o.change_current_state(None, None, Some(Scale::Fractional(scale)), None);
            crate::screens::output_resized(wm, &o);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_requests() {
        assert!(check("NET-1", 1920, 1080, 60_000, 0, false).is_ok());
        assert!(check("LUNEO-TEST-1", 1920, 1080, 60_000, 0, false).is_err());
        assert!(check("NET-", 1920, 1080, 60_000, 0, false).is_err());
        assert!(check("NET-a b", 1920, 1080, 60_000, 0, false).is_err());
        assert!(check("NET-1", 32, 1080, 60_000, 0, false).is_err());
        assert!(check("NET-1", 1920, 1080, 500_000, 0, false).is_err());
        assert!(check("NET-1", 1920, 1080, 60_000, 0, true).is_err());
        assert!(check("NET-1", 1920, 1080, 60_000, MAX, false).is_err());
        assert_eq!(clean_serial("ab:cd 12/x"), "abcd12x");
    }
}
