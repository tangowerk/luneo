//! Monitors on luneo-wm (W8, b-06): what Setup → Monitors, the palette's scale menu and the lid
//! see of luneo-wm's outputs, and luneo-wm's `[[output]]` entries they write.
//!
//! Live data comes from the wl_outputs (name, make and model as the EDID says, the current mode,
//! xdg-output position and logical size; the scale is mode width ÷ logical width) and, from
//! luneo_wm_v1 v5 on, from its `output` events: the full description (make, model, serial: what
//! `desc:` matches), every mode of the connector and outputs that are turned off (they have no
//! wl_output). Without v5 the serial is unknown, so new entries use the connector name.

use serde_json::{Map, Value as Json, json};

/// An output as luneo_wm_v1 v5 reports it (`output` event).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
    pub name: String,
    /// Make, model and serial joined by spaces (luneo_wmconf::description); empty: no EDID.
    pub desc: String,
    /// "WxH@Hz" (Hz with two decimals), preferred first.
    pub modes: Vec<String>,
    pub enabled: bool,
}

/// One wl_output, reduced to what matters here.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Live {
    pub name: String,
    pub make: String,
    pub model: String,
    /// Current mode: pixels and mHz.
    pub mode: (i32, i32, i32),
    /// Every mode the wl_output lists, "WxH@Hz".
    pub modes: Vec<String>,
    pub pos: (i32, i32),
    /// Logical size (xdg-output); None before it is known.
    pub logical: Option<(i32, i32)>,
    /// wl_output transform as a number (0 normal, 1 90, … 4 flipped, … 7 flipped-270).
    pub transform: i64,
}

/// A connected output (on or off).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Out {
    pub name: String,
    /// For `desc:` matching: v5's full description, else "make model" from wl_output (no serial),
    /// empty when the monitor has no EDID name.
    pub desc: String,
    /// `desc` has the serial (v5): good for new `desc:` entries.
    pub full_desc: bool,
    pub w: i64,
    pub h: i64,
    pub hz: f64,
    pub x: i64,
    pub y: i64,
    pub scale: f64,
    /// wl_output transform (0–7, see [`Live::transform`]).
    pub transform: i64,
    pub modes: Vec<String>,
    pub enabled: bool,
}

pub fn mode_str(w: i32, h: i32, mhz: i32) -> String {
    format!("{w}x{h}@{:.2}", mhz as f64 / 1000.0)
}

/// The live list from the wl_outputs (`live`, on outputs only) and v5's reports (`proto`).
pub fn merge(live: &[Live], proto: &[Info]) -> Vec<Out> {
    let mut out = Vec::new();
    for l in live {
        if crate::capture::testmon::is_test(&l.name) {
            continue;
        }
        let p = proto.iter().find(|p| p.name == l.name);
        // luneo-wm says make "luneo" and model = connector when the EDID names nothing.
        let wl_desc = if l.make == "luneo" { String::new() } else { luneo_wmconf::description(&l.make, &l.model, "") };
        let (w, h, mhz) = l.mode;
        // A quarter turn: the logical width runs along the mode's height.
        let along = if l.transform % 2 == 1 { h } else { w };
        let scale = match l.logical {
            Some((lw, _)) if lw > 0 && along > 0 => ((along as f64 / lw as f64) * 120.0).round() / 120.0,
            _ => 1.0,
        };
        let mut modes = p.map(|p| p.modes.clone()).filter(|m| !m.is_empty()).unwrap_or_else(|| l.modes.clone());
        let cur = mode_str(w, h, mhz);
        if !modes.contains(&cur) && w > 0 {
            modes.push(cur);
        }
        out.push(Out {
            name: l.name.clone(),
            desc: p.map_or(wl_desc, |p| p.desc.clone()),
            full_desc: p.is_some(),
            w: w as i64,
            h: h as i64,
            hz: mhz as f64 / 1000.0,
            x: l.pos.0 as i64,
            y: l.pos.1 as i64,
            scale,
            transform: l.transform,
            modes,
            enabled: true,
        });
    }
    // Turned off: no wl_output, only v5 knows them.
    let off: Vec<&Info> = proto.iter().filter(|p| !live.iter().any(|l| l.name == p.name)).collect();
    for p in off {
        let (w, h, hz) = p.modes.first().map_or((0, 0, 0.0), |m| parse_mode(m));
        out.push(Out {
            name: p.name.clone(),
            desc: p.desc.clone(),
            full_desc: true,
            w,
            h,
            hz,
            scale: 1.0,
            modes: p.modes.clone(),
            enabled: false,
            ..Default::default()
        });
    }
    out
}

/// v6's mode list ("WxH@mHz …") as "WxH@Hz" strings.
pub fn proto_modes(s: &str) -> Vec<String> {
    let mut v: Vec<String> = s
        .split_whitespace()
        .filter_map(|m| {
            let (res, mhz) = m.split_once('@')?;
            let (w, h) = res.split_once('x')?;
            Some(mode_str(w.parse().ok()?, h.parse().ok()?, mhz.parse().ok()?))
        })
        .collect();
    v.dedup();
    v
}

pub fn parse_mode(m: &str) -> (i64, i64, f64) {
    let (res, hz) = m.split_once('@').unwrap_or((m, "0"));
    let (w, h) = res.split_once('x').and_then(|(a, b)| Some((a.parse().ok()?, b.parse().ok()?))).unwrap_or((0, 0));
    (w, h, hz.parse().unwrap_or(0.0))
}

fn live(app: &crate::app::App) -> Vec<Live> {
    app.output_infos()
        .into_iter()
        .filter_map(|i| {
            let name = i.name.clone()?;
            let cur = i.modes.iter().find(|m| m.current).or(i.modes.first());
            let mode = cur.map_or((0, 0, 0), |m| (m.dimensions.0, m.dimensions.1, m.refresh_rate));
            let mut modes: Vec<String> = i.modes.iter().map(|m| mode_str(m.dimensions.0, m.dimensions.1, m.refresh_rate)).collect();
            modes.dedup();
            Some(Live { name, make: i.make, model: i.model, mode, modes, pos: i.logical_position.unwrap_or(i.location), logical: i.logical_size, transform: u32::from(i.transform) as i64 })
        })
        .collect()
}

/// luneo-wm's outputs now (connected; turned-off ones only with v5).
pub fn outputs(app: &crate::app::App) -> Vec<Out> {
    merge(&live(app), &app.core.wm.outputs)
}

/// introspect `.wm.outputs`: what Setup sees of luneo-wm's outputs.
pub fn state(app: &crate::app::App) -> Json {
    let v: Vec<Json> = outputs(app)
        .into_iter()
        .map(|o| {
            json!({ "name": o.name, "desc": o.desc, "full_desc": o.full_desc, "mode": [o.w, o.h, o.hz], "pos": [o.x, o.y],
                "scale": o.scale, "modes": o.modes, "enabled": o.enabled })
        })
        .collect();
    Json::Array(v)
}

// ---------------------------------------------------------------------------------------------
// [[output]] entries

/// The entry for an output: its connector name first, else the first `desc:` entry its
/// description starts with (as luneo-wm matches). Without the serial (`full`: false) an entry
/// whose `desc:` starts with our "make model" counts too (the serial is what we can't see).
pub fn entry_for<'a>(entries: &'a [luneo_wmconf::Output], name: &str, desc: &str, full: bool) -> Option<&'a luneo_wmconf::Output> {
    entries.iter().find(|e| e.name == name).or_else(|| {
        entries.iter().find(|e| {
            let Some(d) = e.name.strip_prefix("desc:").map(str::trim).filter(|d| !d.is_empty()) else { return false };
            !desc.is_empty() && (desc.starts_with(d) || (!full && d.starts_with(desc)))
        })
    })
}

/// The name a new entry gets: `desc:<description>` when it carries the serial (portable across
/// ports), else the connector. Internal panels always by connector (they never move).
pub fn new_key(o: &Out) -> String {
    if o.full_desc && !o.desc.is_empty() && !crate::system::is_internal(&o.name) { format!("desc:{}", o.desc) } else { o.name.clone() }
}

/// An entry as JSON keys (what luneo.toml holds, `name` left out).
pub fn entry_json(e: &luneo_wmconf::Output) -> Map<String, Json> {
    let mut m = match serde_json::to_value(e) {
        Ok(Json::Object(m)) => m,
        _ => Map::new(),
    };
    m.remove("name");
    // Defaults the file doesn't need to say.
    if m.get("enabled") == Some(&json!(true)) {
        m.remove("enabled");
    }
    if m.get("vrr") == Some(&json!("fullscreen")) {
        m.remove("vrr");
    }
    m
}

/// Checks an `[[output]]` entry and gives the keys written (`name` first).
pub fn entry_keys(name: &str, entry: &Json) -> Result<Map<String, Json>, String> {
    let Json::Object(m) = entry else { return Err(format!("{name}: output must be an object")) };
    let mut m: Map<String, Json> = m.iter().filter(|(k, v)| !v.is_null() && k.as_str() != "name").map(|(k, v)| (k.clone(), v.clone())).collect();
    m.insert("name".into(), json!(name));
    serde_json::from_value::<luneo_wmconf::Output>(Json::Object(m.clone())).map_err(|e| format!("{name}: {e}"))?;
    Ok(m)
}

/// Sets or removes `[[output]]` entries by their exact name (see setup_wmrules::set_named).
pub fn set_outputs(text: &str, changes: &[crate::setup_wmrules::Change]) -> Result<(String, Vec<crate::setup_wmrules::Old>), String> {
    crate::setup_wmrules::set_named(text, "output", "output entry", changes, entry_keys)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(name: &str, make: &str, model: &str) -> Live {
        Live { name: name.into(), make: make.into(), model: model.into(), mode: (1920, 1200, 60000), modes: vec![], pos: (0, 0), logical: Some((1280, 800)), transform: 0 }
    }

    #[test]
    fn merge_scales_and_descs() {
        let o = merge(&[live("eDP-1", "luneo", "eDP-1"), live("DP-2", "Example Corp", "Wide34")], &[]);
        assert_eq!(o[0].desc, "");
        assert_eq!(o[0].scale, 1.5);
        assert_eq!(o[0].modes, vec!["1920x1200@60.00"]);
        assert_eq!((o[1].desc.as_str(), o[1].full_desc), ("Example Corp Wide34", false));
        assert_eq!(new_key(&o[1]), "DP-2", "no serial: by connector");
        let p = Info { name: "DP-2".into(), desc: "Example Corp Wide34 0x0001".into(), modes: vec!["3440x1440@100.00".into()], enabled: true };
        let off = Info { name: "HDMI-A-1".into(), desc: "".into(), modes: vec!["1920x1080@60.00".into()], enabled: false };
        let o = merge(&[live("eDP-1", "luneo", "eDP-1"), live("DP-2", "Example Corp", "Wide34")], &[p, off]);
        assert_eq!(new_key(&o[1]), "desc:Example Corp Wide34 0x0001");
        assert_eq!(new_key(&o[0]), "eDP-1");
        assert!(o[1].modes.contains(&"3440x1440@100.00".to_string()) && o[1].modes.contains(&"1920x1200@60.00".to_string()));
        assert_eq!((o[2].name.as_str(), o[2].enabled, o[2].w), ("HDMI-A-1", false, 1920));
    }

    #[test]
    fn rotated_scale() {
        // 1920x1200 standing on its side at scale 1.5: 800 logical px wide.
        let mut l = live("eDP-1", "luneo", "eDP-1");
        (l.logical, l.transform) = (Some((800, 1280)), 1);
        let o = merge(&[l], &[]);
        assert_eq!((o[0].scale, o[0].transform), (1.5, 1));
    }

    #[test]
    fn modes_from_v6() {
        assert_eq!(proto_modes("3440x1440@99982 3440x1440@59973 bad 1920x1080@60000"), vec!["3440x1440@99.98", "3440x1440@59.97", "1920x1080@60.00"]);
    }

    #[test]
    fn entries_match_like_luneo_wm() {
        let e: Vec<luneo_wmconf::Output> = luneo_wmconf::parse(
            "[[output]]\nname = \"desc:Example Corp Wide34 0x0001\"\nscale = 1.25\n[[output]]\nname = \"DP-2\"\nscale = 2\n",
        )
        .unwrap()
        .outputs;
        assert_eq!(entry_for(&e, "DP-2", "Example Corp Wide34 0x0001", true).unwrap().scale, Some(2.0), "connector wins");
        assert_eq!(entry_for(&e, "DP-3", "Example Corp Wide34 0x0001", true).unwrap().scale, Some(1.25));
        assert!(entry_for(&e, "DP-3", "Example Corp Wide34", true).is_none());
        assert_eq!(entry_for(&e, "DP-3", "Example Corp Wide34", false).unwrap().scale, Some(1.25), "serial unknown");
        assert!(entry_for(&e, "DP-3", "", false).is_none());
    }

    #[test]
    fn writes_entries() {
        let text = "# mine\n[look]\ngap = 2\n";
        let ch = vec![("DP-2".to_string(), Some(json!({ "scale": 1.5, "mode": "1920x1080@60" })), None)];
        let (t, olds) = set_outputs(text, &ch).unwrap();
        assert_eq!(olds, vec![(None, None)]);
        let c = luneo_wmconf::parse(&t).unwrap();
        assert_eq!(c.outputs[0].name, "DP-2");
        assert_eq!(c.outputs[0].scale, Some(1.5));
        assert!(t.starts_with("# mine\n[look]"));
        let (t2, _) = set_outputs(&t, &[("DP-2".to_string(), Some(json!({ "scale": 1.5 })), None)]).unwrap();
        assert_eq!(luneo_wmconf::parse(&t2).unwrap().outputs[0].mode, None);
        assert!(set_outputs(&t, &[("DP-2".to_string(), Some(json!({ "vrr": "sometimes" })), None)]).is_err());
        let (t3, _) = set_outputs(&t2, &[("DP-2".to_string(), None, None)]).unwrap();
        assert_eq!(t3, text);
    }

    #[test]
    fn entry_json_leaves_defaults_out() {
        let e = &luneo_wmconf::parse("[[output]]\nname = \"eDP-1\"\nscale = 1.5\n").unwrap().outputs[0];
        assert_eq!(Json::Object(entry_json(e)), json!({ "scale": 1.5 }));
    }
}
