//! window.pip: picture-in-picture of an app (crate::pip; Super+P, the frame's app tiles, agents).

use luneo_proto::{Error, code};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value as Json, json};

use super::{Outcome, call, failed, params};
use crate::app::App;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PipParams {
    address: Option<String>,
    state: Option<String>,
}

pub fn window_pip(app: &mut App, p: Json, dry: bool) -> Result<Outcome, Error> {
    let p: PipParams = params(p)?;
    let wm = app.core.wm.wm.clone().ok_or_else(|| Error::new(code::UNAVAILABLE, "no luneo-wm connection"))?;
    if wayland_client::Proxy::version(&wm) < 32 {
        return Err(Error::new(code::UNAVAILABLE, "luneo-wm without window live views (luneo_wm_v1 < 32): restart luneo-wm"));
    }
    let win = match &p.address {
        Some(a) => Some(super::wm_id(app, a)?),
        None => None,
    };
    let on = match p.state.as_deref() {
        None | Some("toggle") => None,
        Some("on") => Some(true),
        Some("off") => Some(false),
        Some(s) => return Err(Error::new(code::INVALID_PARAMS, format!("state {s:?}: on, off or toggle"))),
    };
    let id = win.or_else(|| Some(app.core.wm.focus.0).filter(|f| *f != 0)).ok_or_else(|| failed("no focused app"))?;
    let was = crate::pip::has(app, id);
    let now = if dry { on.unwrap_or(!was) } else { crate::pip::set(app, Some(id), on).map_err(failed)? };
    let addr = crate::wmc::addr(id);
    Ok(Outcome {
        effect: format!("picture-in-picture {} for {addr}", if now { "on" } else { "off" }),
        inverse: (now != was).then(|| call("window.pip", json!({ "address": addr, "state": if was { "on" } else { "off" } }))),
        key: None,
        state: crate::pip::state(app),
    })
}
