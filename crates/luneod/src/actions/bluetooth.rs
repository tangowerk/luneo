//! Bluetooth: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "bluetooth.power",
        class: Class::Reversible,
        summary: "Bluetooth on/off (absent: toggle); turning on also lifts an rfkill soft block",
        schema: schema::<NotifyDndParams>,
        run: bt_power,
        guest: false,
    },
    Def {
        name: "bluetooth.connect",
        class: Class::Reversible,
        summary: "Connect a paired Bluetooth device (name, part of it, or address); runs in the background",
        schema: schema::<BtDeviceParams>,
        run: bt_connect,
        guest: false,
    },
    Def {
        name: "bluetooth.disconnect",
        class: Class::Reversible,
        summary: "Disconnect a Bluetooth device (name, part of it, or address)",
        schema: schema::<BtDeviceParams>,
        run: bt_disconnect,
        guest: false,
    },
    Def {
        name: "bluetooth.trust",
        class: Class::Reversible,
        summary: "Trust a paired Bluetooth device (it may reconnect by itself) or stop trusting it",
        schema: schema::<BtTrustParams>,
        run: bt_trust,
        guest: false,
    },
    Def {
        name: "bluetooth.pair",
        class: Class::Irreversible,
        summary: "Pair with a Bluetooth device found nearby (see bluetooth.discover), then connect; codes are confirmed on screen",
        schema: schema::<BtDeviceParams>,
        run: bt_pair,
        guest: false,
    },
    Def {
        name: "bluetooth.forget",
        class: Class::Irreversible,
        summary: "Remove a paired Bluetooth device (it has to be paired again)",
        schema: schema::<BtDeviceParams>,
        run: bt_forget,
        guest: false,
    },
    Def {
        name: "bluetooth.discover",
        class: Class::ReadOnly,
        summary: "Search for nearby Bluetooth devices for 2 minutes (absent/true) or stop; found devices appear in introspect .bluetooth.devices (rssi set)",
        schema: schema::<NotifyDndParams>,
        run: bt_discover,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BtDeviceParams {
    /// Device name (or a unique part of it) or its address (AA:BB:…).
    device: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct BtTrustParams {
    /// Device name (or a unique part of it) or its address.
    device: String,
    /// true/false; absent toggles.
    on: Option<bool>,
}

pub(super) fn bt_outcome(effect: String, inverse: Option<Call>, key: String, state: Json) -> Outcome {
    Outcome { effect, inverse, key: Some(key), state }
}

pub(super) fn bt_power(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    let was = crate::bluetooth::powered(app).ok_or_else(|| Error::new(code::UNAVAILABLE, "no Bluetooth adapter"))?;
    let on = p.on.unwrap_or(!was);
    if !dry && on != was {
        crate::bluetooth::power(app, on).map_err(failed)?;
    }
    let inverse = (on != was).then(|| call("bluetooth.power", json!({ "on": was })));
    Ok(bt_outcome(format!("Bluetooth {}", if on { "on" } else { "off" }), inverse, "bluetooth.power".into(), json!({ "on": on })))
}

pub(super) fn bt_dev(app: &App, q: &str) -> Result<crate::bluetooth::Device, Error> {
    crate::bluetooth::find(app, q).map_err(|e| Error::new(code::INVALID_PARAMS, e))
}

pub(super) fn bt_connect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !d.paired {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} is not paired: use bluetooth.pair", d.name)));
    }
    if !dry && !d.connected {
        crate::bluetooth::connect(app, &d).map_err(failed)?;
    }
    let inverse = (!d.connected).then(|| call("bluetooth.disconnect", json!({ "device": d.address })));
    let effect = if d.connected { format!("{} is already connected", d.name) } else { format!("connecting {}", d.name) };
    Ok(bt_outcome(effect, inverse, format!("bluetooth.link:{}", d.address), json!({ "device": d.address })))
}

pub(super) fn bt_disconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !dry && d.connected {
        crate::bluetooth::disconnect(app, &d).map_err(failed)?;
    }
    let inverse = d.connected.then(|| call("bluetooth.connect", json!({ "device": d.address })));
    let effect = if d.connected { format!("disconnecting {}", d.name) } else { format!("{} is not connected", d.name) };
    Ok(bt_outcome(effect, inverse, format!("bluetooth.link:{}", d.address), json!({ "device": d.address })))
}

pub(super) fn bt_trust(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtTrustParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    let on = p.on.unwrap_or(!d.trusted);
    if !dry && on != d.trusted {
        crate::bluetooth::trust(app, &d, on).map_err(failed)?;
    }
    let inverse = (on != d.trusted).then(|| call("bluetooth.trust", json!({ "device": d.address, "on": d.trusted })));
    Ok(bt_outcome(format!("{} {}trusted", d.name, if on { "" } else { "not " }), inverse, format!("bluetooth.trust:{}", d.address), json!({ "on": on })))
}

pub(super) fn bt_pair(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if d.paired {
        return Err(Error::new(code::INVALID_PARAMS, format!("{} is already paired", d.name)));
    }
    if !dry {
        crate::bluetooth::pair(app, &d).map_err(failed)?;
    }
    Ok(bt_outcome(format!("pair with {} ({})", d.name, d.address), None, "bluetooth.pair".into(), json!({ "device": d.address })))
}

pub(super) fn bt_forget(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: BtDeviceParams = params(p)?;
    let d = bt_dev(app, &p.device)?;
    if !dry {
        crate::bluetooth::forget(app, &d).map_err(failed)?;
    }
    Ok(bt_outcome(format!("forget {} ({})", d.name, d.address), None, "bluetooth.forget".into(), json!({ "device": d.address })))
}

pub(super) fn bt_discover(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    if crate::bluetooth::powered(app) != Some(true) {
        return Err(Error::new(code::UNAVAILABLE, "Bluetooth is off (bluetooth.power on: true)"));
    }
    let on = p.on.unwrap_or(true);
    if !dry {
        // From the panel's search row tied to the open mode; from outside (AI, MCP) only by time.
        let tied = crate::pages::hosting(app) == Some(crate::palette::Mode::Bluetooth);
        crate::bluetooth::discover(app, on, tied);
    }
    let effect = if on { format!("searching for {} s", crate::bluetooth::DISCOVER_FOR.as_secs()) } else { "search stopped".into() };
    Ok(bt_outcome(effect, None, "bluetooth.discover".into(), json!({ "on": on })))
}
