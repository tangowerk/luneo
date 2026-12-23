//! Network: the actions, their parameters and what they do.

use super::*;

pub(super) const ACTIONS: &[Def] = &[
    Def {
        name: "network.reset_adapter",
        class: Class::ReadOnly,
        summary: "Reset a hung USB network adapter (like replugging it; asks for the password); interface default: the wired one",
        schema: schema::<ResetAdapterParams>,
        run: network_reset_adapter,
        guest: false,
    },
    Def {
        name: "network.wifi",
        class: Class::Reversible,
        summary: "Wi-Fi on/off (absent: toggle)",
        schema: schema::<NotifyDndParams>,
        run: net_wifi,
        guest: false,
    },
    Def {
        name: "network.tailscale",
        class: Class::Reversible,
        summary: "Tailscale on/off (absent: toggle); a node that needs a sign-in opens the login page",
        schema: schema::<NotifyDndParams>,
        run: net_tailscale,
        guest: false,
    },
    Def {
        name: "network.connect",
        class: Class::Reversible,
        summary: "Connect a saved network connection (Wi-Fi, wired, VPN) or an open Wi-Fi in range; networks with a new password are joined in the panel (panel_show mode network), never through this action",
        schema: schema::<NetParams>,
        run: net_connect,
        guest: false,
    },
    Def {
        name: "network.disconnect",
        class: Class::Reversible,
        summary: "Disconnect a network connection (name or uuid, see desktop_state network.active)",
        schema: schema::<NetParams>,
        run: net_disconnect,
        guest: false,
    },
    Def {
        name: "network.autoconnect",
        class: Class::Reversible,
        summary: "Whether a saved network connection comes up by itself (absent: toggle)",
        schema: schema::<NetAutoParams>,
        run: net_autoconnect,
        guest: false,
    },
    Def {
        name: "network.forget",
        class: Class::Irreversible,
        summary: "Delete a saved network connection (its password too)",
        schema: schema::<NetParams>,
        run: net_forget,
        guest: false,
    },
    Def {
        name: "network.scan",
        class: Class::ReadOnly,
        summary: "Scan for Wi-Fi networks; the result appears in desktop_state network.in_range a few seconds later",
        schema: schema::<Empty>,
        run: net_scan,
        guest: false,
    },
];

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NetParams {
    /// Saved connection name or uuid, or a Wi-Fi name (SSID) in range; a unique part is enough.
    network: String,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct NetAutoParams {
    network: String,
    /// true/false; absent toggles.
    on: Option<bool>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ResetAdapterParams {
    /// Interface name (eth0); default: the wired adapter.
    #[serde(default)]
    interface: Option<String>,
}

pub(super) fn network_reset_adapter(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: ResetAdapterParams = params(p)?;
    let effect = crate::wired::reset(app, p.interface.as_deref(), dry).map_err(failed)?;
    Ok(Outcome { effect, inverse: None, key: None, state: Json::Null })
}

pub(super) fn net_target(app: &mut App, q: &str) -> Result<crate::network::Target, Error> {
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    crate::network::find(app, q).map_err(|e| Error::new(code::INVALID_PARAMS, e))
}

pub(super) fn net_saved(app: &mut App, q: &str) -> Result<crate::network::Saved, Error> {
    match net_target(app, q)? {
        crate::network::Target::Saved(s) => Ok(s),
        crate::network::Target::New(w) => Err(Error::new(code::INVALID_PARAMS, format!("{} is not a saved connection", w.ssid))),
    }
}

pub(super) fn net_outcome(effect: String, inverse: Option<Call>, key: String, state: Json) -> Outcome {
    Outcome { effect, inverse, key: Some(key), state }
}

pub(super) fn net_wifi(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    let r = app.core.network.as_ref().map(|n| n.radio.clone()).unwrap_or_default();
    if r.iface.is_none() {
        return Err(Error::new(code::UNAVAILABLE, "no Wi-Fi device"));
    }
    let was = r.enabled;
    let on = p.on.unwrap_or(!was);
    if !dry && on != was {
        crate::network::set_wifi(app, on).map_err(failed)?;
    }
    let mut effect = format!("Wi-Fi {}", if on { "on" } else { "off" });
    if on && !r.hw_enabled {
        effect.push_str(" (the hardware switch keeps it off)");
    }
    Ok(net_outcome(effect, (on != was).then(|| call("network.wifi", json!({ "on": was }))), "network.wifi".into(), json!({ "on": on })))
}

pub(super) fn net_tailscale(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NotifyDndParams = params(p)?;
    if !crate::tailscale::present() {
        return Err(Error::new(code::UNAVAILABLE, "Tailscale isn't installed"));
    }
    let was = app.core.tailscale.info.as_ref().is_some_and(|i| i.running());
    let on = p.on.unwrap_or(!was);
    let effect = if dry {
        format!("Tailscale {}", if on { "on" } else { "off" })
    } else if on == was {
        format!("Tailscale is already {}", if on { "on" } else { "off" })
    } else {
        crate::tailscale::set(app, on).map_err(failed)?
    };
    let inverse = (on != was).then(|| call("network.tailscale", json!({ "on": was })));
    Ok(net_outcome(effect, inverse, "network.tailscale".into(), json!({ "on": on })))
}

pub(super) fn net_connect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    match net_target(app, &p.network)? {
        crate::network::Target::Saved(s) => {
            let state = app.core.network.as_ref().and_then(|n| n.active_of(&s.uuid)).map(|a| a.state);
            let up = state == Some(2);
            // Still coming up (e.g. no DHCP answer): activating again starts over.
            if !dry && !up {
                crate::network::activate(app, &s).map_err(failed)?;
            }
            let effect = match state {
                Some(2) => format!("{} is already connected", s.id),
                Some(_) => format!("trying {} again", s.id),
                None => format!("connecting {}", s.id),
            };
            let inverse = state.is_none().then(|| call("network.disconnect", json!({ "network": s.uuid })));
            Ok(net_outcome(effect, inverse, format!("network.link:{}", s.uuid), json!({ "network": s.id })))
        }
        crate::network::Target::New(w) => {
            if w.secured() {
                return Err(Error::new(
                    code::INVALID_PARAMS,
                    format!("{} needs a password: the user joins it in the panel (panel:show mode network)", w.ssid),
                ));
            }
            if !dry {
                crate::network::connect_new(app, &w, None).map_err(failed)?;
            }
            Ok(net_outcome(format!("joining {} (open network)", w.ssid), None, format!("network.join:{}", w.ssid), json!({ "network": w.ssid })))
        }
    }
}

pub(super) fn net_disconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    let up = app.core.network.as_ref().is_some_and(|n| n.active_of(&s.uuid).is_some());
    if !dry && up {
        crate::network::deactivate(app, &s.uuid).map_err(failed)?;
    }
    let effect = if up { format!("disconnecting {}", s.id) } else { format!("{} is not connected", s.id) };
    let inverse = up.then(|| call("network.connect", json!({ "network": s.uuid })));
    Ok(net_outcome(effect, inverse, format!("network.link:{}", s.uuid), json!({ "network": s.id })))
}

pub(super) fn net_autoconnect(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetAutoParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    let on = p.on.unwrap_or(!s.autoconnect);
    if !dry && on != s.autoconnect {
        crate::network::set_autoconnect(app, &s, on).map_err(failed)?;
    }
    let inverse = (on != s.autoconnect).then(|| call("network.autoconnect", json!({ "network": s.uuid, "on": s.autoconnect })));
    Ok(net_outcome(
        format!("{} {}", s.id, if on { "connects by itself" } else { "connects only when asked" }),
        inverse,
        format!("network.auto:{}", s.uuid),
        json!({ "on": on }),
    ))
}

pub(super) fn net_forget(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: NetParams = params(p)?;
    let s = net_saved(app, &p.network)?;
    if !dry {
        crate::network::forget(app, &s).map_err(failed)?;
    }
    Ok(net_outcome(format!("forget {} ({})", s.id, s.kind), None, "network.forget".into(), json!({ "network": s.id })))
}

pub(super) fn net_scan(app: &mut App, _p: Json, dry: bool) -> Result<Outcome, Error> {
    crate::network::refresh(app).map_err(|e| Error::new(code::UNAVAILABLE, format!("NetworkManager: {e}")))?;
    if !dry {
        crate::network::scan(app);
    }
    Ok(net_outcome("scanning for Wi-Fi networks".into(), None, "network.scan".into(), json!({})))
}
