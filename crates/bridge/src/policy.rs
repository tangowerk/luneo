//! What a companion device may do and see (B-115): an allowlist per scope, the events it may
//! subscribe to, the source addresses that may connect, and the privacy cut (notification
//! texts only with `--notify-bodies`, items without commands or paths).

use std::net::IpAddr;

use serde_json::{Value as Json, json};

use crate::store::{CONTROL, READ};

/// Actions a device with `read` may run (they change nothing).
const READ_ACTIONS: &[&str] = &["notify.list"];
/// Actions a device with `control` may run: reversible ones (journaled with the device as
/// origin) and two that change nothing lasting (no journal).
const CONTROL_ACTIONS: &[&str] = &[
    "audio.volume",
    "audio.mute",
    "audio.output",
    "audio.input",
    "notify.dnd",
    "workspace.focus",
    "media.control",
    "notify.dismiss",
];
/// Event name prefixes a device may receive.
pub const EVENTS: &[&str] = &["state.", "notify", "items", "lock"];

pub enum Verdict {
    Allow,
    /// Outside the device's scopes (or never allowed).
    Forbidden(String),
}

fn has(scopes: &[String], s: &str) -> bool {
    scopes.iter().any(|x| x == s)
}

/// May a device with `scopes` send `method` (with `params`)?
pub fn check(scopes: &[String], method: &str, params: &Json) -> Verdict {
    let need = |s: &str, what: &str| {
        if has(scopes, s) { Verdict::Allow } else { Verdict::Forbidden(format!("{what} needs the {s} scope")) }
    };
    match method {
        "ping" => Verdict::Allow,
        "companion.state" | "subscribe" | "media.art" => need(READ, method),
        "undo" => need(CONTROL, "undo"),
        "action.run" => {
            let name = params["name"].as_str().unwrap_or("");
            if params["confirm"].as_bool() == Some(true) {
                return Verdict::Forbidden("confirmed (irreversible) actions are never allowed".into());
            }
            if READ_ACTIONS.contains(&name) {
                need(READ, name)
            } else if CONTROL_ACTIONS.contains(&name) {
                need(CONTROL, name)
            } else {
                Verdict::Forbidden(format!("{name:?} is not allowed for companion devices"))
            }
        }
        other => Verdict::Forbidden(format!("{other:?} is not allowed for companion devices")),
    }
}

/// The event prefixes to ask luneod for, from what the device asked: only allowed ones
/// (`[""]` or none means all allowed events).
pub fn subscriptions(asked: &[String]) -> Vec<String> {
    if asked.is_empty() {
        return EVENTS.iter().map(|s| s.to_string()).collect();
    }
    let mut out: Vec<String> = Vec::new();
    for p in asked {
        for root in EVENTS {
            let take = if root.starts_with(p.as_str()) {
                Some(root.to_string())
            } else if p.starts_with(root) {
                Some(p.clone())
            } else {
                None
            };
            if let Some(t) = take
                && !out.contains(&t)
            {
                out.push(t);
            }
        }
    }
    out
}

pub fn event_allowed(name: &str) -> bool {
    EVENTS.iter().any(|p| name.starts_with(p))
}

/// One of luneod's items as a device sees it.
pub fn item(i: &Json, bodies: bool) -> Json {
    let mut v = json!({
        "id": i["id"], "kind": i["kind"], "source": i["source"],
        "app": i["app"].as_str().or(i["notif"]["app"].as_str()).or(i["source"].as_str()),
        "title": i["title"], "body": if bodies { i["body"].clone() } else { json!("") }, "urgency": i["urgency"],
        "created": i["created"], "read": i["read"], "dismissable": i["dismissable"],
    });
    if let Some(o) = v.as_object_mut() {
        o.retain(|_, x| !x.is_null());
    }
    v
}

/// An event's data as the device gets it (None: drop the event).
pub fn event(name: &str, data: Json, bodies: bool) -> Option<Json> {
    if !event_allowed(name) {
        return None;
    }
    Some(match name {
        "items" => json!(data.as_array().map(|v| v.iter().map(|i| item(i, bodies)).collect::<Vec<_>>()).unwrap_or_default()),
        "lock" => json!({ "state": data["state"] }),
        "notify" => json!({ "id": data["id"], "app": data["app"], "summary": data["summary"] }),
        "state.notify" => notify_area(data, bodies),
        _ => data,
    })
}

fn notify_area(mut a: Json, bodies: bool) -> Json {
    if let Some(items) = a["items"].as_array().cloned() {
        a["items"] = json!(items.iter().map(|i| item(i, bodies)).collect::<Vec<_>>());
    }
    a
}

/// A reply's result as the device gets it (`method` as the device sent it).
pub fn result(method: &str, action: Option<&str>, mut r: Json, bodies: bool) -> Json {
    match (method, action) {
        ("companion.state", _) => {
            if let Some(n) = r.get_mut("notify") {
                *n = notify_area(n.take(), bodies);
            }
            r
        }
        ("action.run", Some("notify.list")) if !bodies => {
            if let Some(list) = r["state"].as_array_mut() {
                for n in list {
                    n["body"] = json!("");
                }
            }
            r
        }
        _ => r,
    }
}

// ---------------------------------------------------------------------------------------------
// Source addresses

#[derive(Clone, Debug, PartialEq)]
pub enum Net {
    Tailscale,
    Lan,
    Local,
    Cidr(IpAddr, u8),
}

pub fn parse_listen(list: &str) -> Result<Vec<Net>, String> {
    list.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| match s {
            "tailscale" => Ok(Net::Tailscale),
            "lan" => Ok(Net::Lan),
            "local" => Ok(Net::Local),
            _ => {
                let (ip, bits) = s.split_once('/').ok_or_else(|| format!("listen {s:?}: tailscale, lan, local or a CIDR"))?;
                let ip: IpAddr = ip.parse().map_err(|_| format!("listen {s:?}: bad address"))?;
                let bits: u8 = bits.parse().map_err(|_| format!("listen {s:?}: bad prefix"))?;
                let max = if ip.is_ipv4() { 32 } else { 128 };
                if bits > max {
                    return Err(format!("listen {s:?}: prefix > {max}"));
                }
                Ok(Net::Cidr(ip, bits))
            }
        })
        .collect()
}

fn in_net(ip: IpAddr, net: IpAddr, bits: u8) -> bool {
    match (ip, net) {
        (IpAddr::V4(a), IpAddr::V4(n)) => {
            let m = if bits == 0 { 0 } else { u32::MAX << (32 - bits as u32) };
            u32::from(a) & m == u32::from(n) & m
        }
        (IpAddr::V6(a), IpAddr::V6(n)) => {
            let m = if bits == 0 { 0 } else { u128::MAX << (128 - bits as u32) };
            u128::from(a) & m == u128::from(n) & m
        }
        _ => false,
    }
}

fn cidr(ip: IpAddr, s: &str, bits: u8) -> bool {
    in_net(ip, s.parse().expect("valid constant"), bits)
}

pub fn is_tailscale(ip: IpAddr) -> bool {
    cidr(ip, "100.64.0.0", 10) || cidr(ip, "fd7a:115c:a1e0::", 48)
}

pub fn is_lan(ip: IpAddr) -> bool {
    if is_tailscale(ip) {
        return false;
    }
    ["10.0.0.0/8", "172.16.0.0/12", "192.168.0.0/16", "169.254.0.0/16", "fc00::/7", "fe80::/10"].iter().any(|n| {
        let (a, b) = n.split_once('/').expect("constant");
        cidr(ip, a, b.parse().expect("constant"))
    })
}

/// Whether a peer at `ip` may connect.
pub fn allowed(nets: &[Net], ip: IpAddr) -> bool {
    let ip = match ip {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(ip, IpAddr::V4),
        v4 => v4,
    };
    nets.iter().any(|n| match n {
        Net::Tailscale => is_tailscale(ip),
        Net::Lan => is_lan(ip),
        Net::Local => ip.is_loopback(),
        Net::Cidr(net, bits) => in_net(ip, *net, *bits),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn scopes() {
        let rw = s(&["read", "control"]);
        let ro = s(&["read"]);
        let run = |n: &str| json!({ "name": n, "params": {} });
        assert!(matches!(check(&rw, "action.run", &run("audio.mute")), Verdict::Allow));
        assert!(matches!(check(&ro, "action.run", &run("audio.mute")), Verdict::Forbidden(_)));
        assert!(matches!(check(&ro, "action.run", &run("notify.list")), Verdict::Allow));
        assert!(matches!(check(&rw, "action.run", &run("system.shutdown")), Verdict::Forbidden(_)));
        assert!(matches!(check(&rw, "action.run", &run("audio.move")), Verdict::Forbidden(_)));
        assert!(matches!(check(&rw, "action.run", &json!({ "name": "audio.mute", "confirm": true })), Verdict::Forbidden(_)));
        assert!(matches!(check(&ro, "undo", &json!({})), Verdict::Forbidden(_)));
        assert!(matches!(check(&rw, "config.reload", &json!({})), Verdict::Forbidden(_)));
        assert!(matches!(check(&rw, "mcp.call", &json!({})), Verdict::Forbidden(_)));
        assert!(matches!(check(&rw, "introspect", &json!({})), Verdict::Forbidden(_)));
    }

    #[test]
    fn subscription_prefixes() {
        assert_eq!(subscriptions(&s(&[""])), s(&["state.", "notify", "items", "lock"]));
        assert_eq!(subscriptions(&s(&["state.audio", "hypr."])), s(&["state.audio"]));
        assert_eq!(subscriptions(&s(&["st", "notify"])), s(&["state.", "notify"]));
        assert!(!event_allowed("hypr.focus") && !event_allowed("capture") && event_allowed("state.load"));
    }

    #[test]
    fn bodies_are_cut() {
        let i = json!({ "id": "n1", "kind": "notice", "source": "kitty", "title": "T", "body": "secret", "target": { "command": "x" }, "notif": { "app": "kitty" } });
        let v = event("items", json!([i]), false).unwrap();
        assert_eq!(v[0]["body"], "");
        assert!(v[0].get("target").is_none());
        assert_eq!(event("items", json!([i]), true).unwrap()[0]["body"], "secret");
        let st = json!({ "notify": { "dnd": false, "items": [{ "id": "n1", "body": "secret" }] } });
        assert_eq!(result("companion.state", None, st, false)["notify"]["items"][0]["body"], "");
        let l = json!({ "state": [{ "id": "n1", "body": "secret" }] });
        assert_eq!(result("action.run", Some("notify.list"), l, false)["state"][0]["body"], "");
        assert_eq!(event("lock", json!({ "state": "locked", "pid": 5 }), false).unwrap(), json!({ "state": "locked" }));
        assert!(event("capture", json!({}), false).is_none());
    }

    #[test]
    fn sources() {
        let n = parse_listen("tailscale,lan").unwrap();
        let ok = |a: &str| allowed(&n, a.parse().unwrap());
        assert!(ok("100.101.102.103") && ok("192.168.1.20") && ok("10.1.2.3") && ok("fe80::1") && ok("::ffff:192.168.1.2"));
        assert!(!ok("8.8.8.8") && !ok("127.0.0.1") && !ok("100.63.0.1") && !ok("2001:db8::1"));
        let lan = parse_listen("lan").unwrap();
        assert!(!allowed(&lan, "fd7a:115c:a1e0::5".parse().unwrap()));
        assert!(allowed(&parse_listen("local").unwrap(), "::1".parse().unwrap()));
        assert!(allowed(&parse_listen("203.0.113.0/24").unwrap(), "203.0.113.9".parse().unwrap()));
        assert!(parse_listen("wifi").is_err());
    }
}
