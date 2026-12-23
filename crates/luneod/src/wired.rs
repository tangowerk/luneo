//! Wired network health (after the dock incident of 2026-12-05): a USB Ethernet adapter
//! (RTL8153 in the author's dock) can come back from a replug "up" with carrier but receive nothing, so
//! DHCP never answers and NetworkManager retries every 45 s forever. luneod notices a cable
//! that has had no address for [`STUCK_AFTER`]: if the interface received (almost) nothing in
//! that time and sits on USB, the toast offers a reset (the root helper, through pkexec and
//! luneo's polkit dialog); otherwise it says that the router doesn't answer.
//!
//! Checked when NetworkManager's state changes (crate::sysbus), and every [`CHECK_EVERY`] only
//! while a wired connection waits for its address: no cost while the cable is up or out.

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::{Value as Json, json};

use crate::app::App;
use crate::items::{self, Target, Urgency};

/// Root helper (scripts/install-net-helper.sh), run through pkexec.
/// Root helper (`luneo_proto::helper`): /usr/lib/luneo (package) or /usr/local/lib/luneo (scripts/).
pub fn helper() -> std::path::PathBuf {
    luneo_proto::helper("net-reset")
}
/// Longer than one DHCP attempt of NetworkManager (45 s).
const STUCK_AFTER: Duration = Duration::from_secs(50);
const CHECK_EVERY: Duration = Duration::from_secs(15);
/// Fewer packets than this in [`STUCK_AFTER`]: the adapter receives nothing.
const MIN_RX: u64 = 5;
const ITEM: &str = "wired";

#[derive(Default)]
pub struct State {
    /// Since when the cable waits for an address, and the received packets then.
    since: Option<(Instant, u64)>,
    timer: Option<RegistrationToken>,
    toasted: bool,
    resetting: bool,
    /// Last verdict (introspection): "ok", "no cable", "waiting", "adapter hangs", "no dhcp".
    verdict: &'static str,
}

fn rx_packets(iface: &str) -> Option<u64> {
    std::fs::read_to_string(format!("/sys/class/net/{iface}/statistics/rx_packets")).ok()?.trim().parse().ok()
}

/// The interface sits on a USB device (a dock or dongle), so de-authorizing it resets it.
pub fn is_usb(iface: &str) -> bool {
    std::fs::canonicalize(format!("/sys/class/net/{iface}/device")).is_ok_and(|p| p.to_string_lossy().contains("/usb"))
}

/// NetworkManager is bringing the cable up (prepare … ip-check) or the last try failed.
fn waiting(state: u32) -> bool {
    (40..100).contains(&state) || state == 120
}

fn wired(app: &App) -> Option<(String, u32)> {
    let n = app.core.network.as_ref()?;
    Some((n.radio.wired_iface.clone()?, n.radio.wired_state))
}

/// Re-reads NetworkManager's wired device and judges it.
pub fn check(app: &mut App) {
    if app.core.network.is_none() || crate::network::refresh(app).is_err() {
        return;
    }
    let now = Instant::now();
    let Some((iface, state)) = wired(app) else {
        clear(app, "no adapter");
        return;
    };
    let st = &mut app.core.wired;
    // 30 (disconnected) between two DHCP tries keeps the clock running, but never starts it:
    // a cable the user disconnected on purpose is fine.
    if !(waiting(state) || state == 30 && st.since.is_some()) {
        clear(app, if state == 100 { "ok" } else if state <= 20 { "no cable" } else { "idle" });
        return;
    }
    let rx = rx_packets(&iface).unwrap_or(0);
    let (t0, rx0) = *st.since.get_or_insert((now, rx));
    st.verdict = "waiting";
    if now.duration_since(t0) >= STUCK_AFTER && !st.toasted && !st.resetting {
        st.toasted = true;
        let hangs = rx.saturating_sub(rx0) < MIN_RX;
        st.verdict = if hangs { "adapter hangs" } else { "no dhcp" };
        let mut it = if hangs && is_usb(&iface) {
            let mut it = items::needs(ITEM, "network", "Wired network adapter hangs", format!("Cable is in, but nothing arrives on {iface}"), Urgency::Normal);
            it.target = Some(Target::Run("network.reset_adapter".into(), json!({ "interface": iface })));
            it.action = Some("Reset".into());
            it
        } else {
            let body = if hangs { format!("nothing arrives on {iface}: check the cable") } else { format!("the router doesn't give {iface} an address") };
            let mut it = items::needs(ITEM, "network", "Wired network: no address", body, Urgency::Normal);
            it.target = Some(Target::Run("panel.show".into(), json!({ "mode": "network" })));
            it.action = Some("Network".into());
            it
        };
        it.dismissable = true;
        crate::status::set(app, ITEM, Some(it));
    }
    arm(app);
}

fn arm(app: &mut App) {
    if app.core.wired.timer.is_some() {
        return;
    }
    let t = app.handle().insert_source(Timer::from_duration(CHECK_EVERY), |_, _, app: &mut App| {
        app.core.wired.timer = None;
        check(app);
        TimeoutAction::Drop
    });
    app.core.wired.timer = t.ok();
}

fn clear(app: &mut App, verdict: &'static str) {
    let st = &mut app.core.wired;
    st.since = None;
    st.toasted = false;
    st.verdict = verdict;
    if let Some(t) = st.timer.take() {
        app.handle().remove(t);
    }
    crate::status::set(app, ITEM, None);
}

/// Resets a USB network adapter through the root helper (asks for the password).
pub fn reset(app: &mut App, iface: Option<&str>, dry: bool) -> Result<String, String> {
    let iface = match iface.filter(|s| !s.is_empty()) {
        Some(i) => i.to_string(),
        None => wired(app).map(|w| w.0).ok_or("no wired network adapter")?,
    };
    if !is_usb(&iface) {
        return Err(format!("{iface} is not a USB adapter: luneo can only reset those"));
    }
    if !helper().is_file() {
        return Err("the reset helper isn't installed: sudo scripts/install-net-helper.sh".into());
    }
    let effect = format!("reset network adapter {iface}");
    if dry {
        return Ok(effect);
    }
    if app.core.wired.resetting {
        return Err("a reset is already running".into());
    }
    app.core.wired.resetting = true;
    crate::status::set(app, ITEM, None);
    let argv = vec!["pkexec".to_string(), helper().to_string_lossy().into_owned(), iface.clone()];
    let r = crate::spawn::spawn(
        app,
        &argv,
        Some(Box::new(move |app: &mut App, code| {
            let st = &mut app.core.wired;
            st.resetting = false;
            st.since = None;
            st.toasted = false;
            eprintln!("luneod: net-reset {iface}: {code:?}");
            let (title, body) = match code {
                Some(0) => ("Network adapter reset".to_string(), format!("{iface} reconnects in a few seconds")),
                // pkexec: 126 = not authorized / dialog dismissed.
                Some(126) => ("Adapter reset cancelled".to_string(), String::new()),
                _ => (format!("Could not reset {iface}"), "see the journal of luneod".to_string()),
            };
            let mut it = items::needs(ITEM, "network", title, body, Urgency::Normal);
            it.kind = items::Kind::Notice;
            it.dismissable = true;
            crate::status::set(app, ITEM, Some(it));
        })),
    );
    if let Err(e) = r {
        app.core.wired.resetting = false;
        return Err(e);
    }
    Ok(effect)
}

pub fn state(app: &App) -> Json {
    let st = &app.core.wired;
    json!({
        "verdict": st.verdict,
        "waiting_s": st.since.map(|(t, _)| t.elapsed().as_secs()),
        "toasted": st.toasted,
        "resetting": st.resetting,
        "helper": helper().is_file(),
        "usb": wired(app).is_some_and(|(i, _)| is_usb(&i)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_states() {
        assert!(waiting(70) && waiting(40) && waiting(120));
        assert!(!waiting(100) && !waiting(20) && !waiting(30));
    }
}
