//! Native PipeWire connection: default sink/source volume and mute, read and set.
//!
//! The PipeWire loop's fd sits in calloop; PipeWire callbacks only update [`Shared`], and
//! luneod compares a snapshot after each iteration (OSD for external changes). Volume is set
//! like WirePlumber does it: on the device's active route when the node belongs to one, else
//! on the node's Props. Percent is the cubic (perceptual) volume, as in wpctl/pavucontrol.

use std::cell::RefCell;
use std::collections::HashMap;
use std::io::Cursor;
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, RawFd};
use std::rc::Rc;
use std::time::{Duration, Instant};

/// Longest wait for PipeWire to confirm a value we set.
const PENDING_MAX: Duration = Duration::from_millis(1000);

use calloop::generic::Generic;
use calloop::timer::{TimeoutAction, Timer};
use calloop::{Interest, Mode, PostAction};
use pipewire as pw;
use pw::spa::param::ParamType;
use pw::spa::pod::deserialize::PodDeserializer;
use pw::spa::pod::serialize::PodSerializer;
use pw::spa::pod::{Object, Pod, Property, PropertyFlags, Value, ValueArray};
use pw::spa::sys as spa;
use pw::spa::utils::Id;
use pw::types::ObjectType;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::app::App;
use crate::osd::{OsdKind, OsdState};

#[derive(Serialize, Deserialize, Debug, Clone, Copy, PartialEq, Eq, Default, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// Default sink (speakers, headphones).
    #[default]
    Output,
    /// Default source (microphone).
    Input,
}

impl Target {
    pub fn as_str(self) -> &'static str {
        match self {
            Target::Output => "output",
            Target::Input => "input",
        }
    }
    fn osd_kind(self) -> OsdKind {
        match self {
            Target::Output => OsdKind::Volume,
            Target::Input => OsdKind::Mic,
        }
    }
}

/// A sink in the output picker.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Output {
    pub name: String,
    pub desc: String,
    pub default: bool,
}

/// Volume of one default device as luneo shows it.
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Level {
    pub node: String,
    /// 0..=100 (cubic), may exceed 100 when something else over-amplified.
    pub percent: u8,
    pub muted: bool,
}

struct NodeEntry {
    proxy: pw::node::Node,
    _listener: pw::node::NodeListener,
    name: String,
    /// `node.description` (shown in the output picker).
    desc: String,
    sink: bool,
    device_id: Option<u32>,
    profile_device: Option<i32>,
    volumes: Option<Vec<f32>>,
    mute: Option<bool>,
}

struct Route {
    index: i32,
    device: i32,
    output: bool,
    /// false: the port reports nothing plugged in (unplugged HDMI/DP).
    available: bool,
}

struct DeviceEntry {
    proxy: pw::device::Device,
    _listener: pw::device::DeviceListener,
    routes: Vec<Route>,
}

#[derive(Default)]
struct Shared {
    default_sink: Option<String>,
    default_source: Option<String>,
    nodes: HashMap<u32, NodeEntry>,
    devices: HashMap<u32, DeviceEntry>,
    metadata: Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>,
    dead: bool,
}

struct LoopFd(RawFd);
impl AsFd for LoopFd {
    fn as_fd(&self) -> BorrowedFd<'_> {
        // SAFETY: the fd belongs to the PipeWire loop, which outlives this source: the source
        // is removed before `Audio` (and with it the loop) is dropped.
        unsafe { BorrowedFd::borrow_raw(self.0) }
    }
}

pub struct Audio {
    shared: Rc<RefCell<Shared>>,
    _reg_listener: pw::registry::Listener,
    _core_listener: pw::core::Listener,
    _registry: pw::registry::RegistryRc,
    _core: pw::core::CoreRc,
    _context: pw::context::ContextRc,
    mainloop: pw::main_loop::MainLoopRc,
    token: Option<calloop::RegistrationToken>,
    /// Last level seen per target, to tell external changes from echoes of our own.
    last: [Option<Level>; 2],
    /// Level we set and PipeWire has not confirmed yet. Older values arriving meanwhile are
    /// stale echoes of earlier steps (key repeat is faster than the round trip).
    pending: [Option<(Level, Instant)>; 2],
}

fn idx(t: Target) -> usize {
    t as usize
}

/// Percent (cubic) of linear channel volumes: the loudest channel counts.
fn percent(vols: &[f32]) -> u8 {
    let v = vols.iter().cloned().fold(0.0f32, f32::max).max(0.0);
    (v.cbrt() * 100.0).round().min(255.0) as u8
}

fn linear(percent: u8) -> f32 {
    (percent as f32 / 100.0).powi(3)
}

// Fields are read one by one: whole Route objects contain values PodDeserializer rejects.
fn float_array(pod: &Pod) -> Option<Vec<f32>> {
    match PodDeserializer::deserialize_any_from(pod.as_bytes()) {
        Ok((_, Value::ValueArray(ValueArray::Float(v)))) if !v.is_empty() => Some(v),
        _ => None,
    }
}

fn parse_props(pod: &Pod) -> (Option<Vec<f32>>, Option<bool>) {
    let Ok(obj) = pod.as_object() else { return (None, None) };
    let vols = obj.find_prop(Id(spa::SPA_PROP_channelVolumes)).and_then(|p| float_array(p.value()));
    let mute = obj.find_prop(Id(spa::SPA_PROP_mute)).and_then(|p| p.value().get_bool().ok());
    (vols, mute)
}

fn parse_route(pod: &Pod) -> Option<Route> {
    let obj = pod.as_object().ok()?;
    let int = |k| obj.find_prop(Id(k)).and_then(|p| p.value().get_int().ok());
    let dir = obj.find_prop(Id(spa::SPA_PARAM_ROUTE_direction))?.value().get_id().ok()?;
    Some(Route {
        index: int(spa::SPA_PARAM_ROUTE_index)?,
        device: int(spa::SPA_PARAM_ROUTE_device)?,
        output: dir.0 == spa::SPA_DIRECTION_OUTPUT,
        available: obj
            .find_prop(Id(spa::SPA_PARAM_ROUTE_available))
            .and_then(|p| p.value().get_id().ok())
            .is_none_or(|a| a.0 != spa::SPA_PARAM_AVAILABILITY_no),
    })
}

fn prop(key: u32, value: Value) -> Property {
    Property { key, flags: PropertyFlags::empty(), value }
}

fn serialize(v: &Value) -> Result<Vec<u8>, String> {
    PodSerializer::serialize(Cursor::new(Vec::new()), v)
        .map(|(c, _)| c.into_inner())
        .map_err(|e| format!("pod: {e:?}"))
}

/// Default node name from the metadata JSON value `{"name":"…"}`.
fn default_name(value: Option<&str>) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(value?).ok()?;
    v.get("name")?.as_str().map(str::to_string)
}

impl Audio {
    fn connect() -> Result<Audio, String> {
        let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| format!("pipewire: {e}"))?;
        let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| format!("pipewire: {e}"))?;
        let core = context.connect_rc(None).map_err(|e| format!("pipewire: {e}"))?;
        let registry = core.get_registry_rc().map_err(|e| format!("pipewire: {e}"))?;
        let shared = Rc::new(RefCell::new(Shared::default()));

        let sh = Rc::downgrade(&shared);
        let core_listener = core
            .add_listener_local()
            .error(move |id, _seq, res, msg| {
                if id == pw::core::PW_ID_CORE {
                    eprintln!("luneod: pipewire core error {res}: {msg}");
                    if let Some(s) = sh.upgrade() {
                        s.borrow_mut().dead = true;
                    }
                }
            })
            .register();

        let reg_weak = registry.downgrade();
        let sh_add = Rc::downgrade(&shared);
        let sh_rm = Rc::downgrade(&shared);
        let reg_listener = registry
            .add_listener_local()
            .global(move |g| {
                let (Some(reg), Some(shared)) = (reg_weak.upgrade(), sh_add.upgrade()) else { return };
                let props = g.props;
                let get = |k: &str| props.and_then(|p| p.get(k));
                match g.type_ {
                    ObjectType::Metadata if get("metadata.name") == Some("default") => {
                        let Ok(md) = reg.bind::<pw::metadata::Metadata, _>(g) else { return };
                        let sh = Rc::downgrade(&shared);
                        let l = md
                            .add_listener_local()
                            .property(move |subject, key, _type, value| {
                                let Some(s) = sh.upgrade() else { return 0 };
                                if subject != 0 {
                                    return 0;
                                }
                                let mut s = s.borrow_mut();
                                match key {
                                    Some("default.audio.sink") => s.default_sink = default_name(value),
                                    Some("default.audio.source") => s.default_source = default_name(value),
                                    None => {
                                        s.default_sink = None;
                                        s.default_source = None;
                                    }
                                    _ => {}
                                }
                                0
                            })
                            .register();
                        shared.borrow_mut().metadata = Some((md, l));
                    }
                    ObjectType::Node => {
                        let sink = match get("media.class") {
                            Some("Audio/Sink") => true,
                            Some("Audio/Source") => false,
                            _ => return,
                        };
                        let Ok(node) = reg.bind::<pw::node::Node, _>(g) else { return };
                        let id = g.id;
                        let sh = Rc::downgrade(&shared);
                        let sh_info = Rc::downgrade(&shared);
                        let l = node
                            .add_listener_local()
                            // card.profile.device is only in the full node info, not the global.
                            .info(move |info| {
                                let (Some(s), Some(props)) = (sh_info.upgrade(), info.props()) else { return };
                                if let Some(n) = s.borrow_mut().nodes.get_mut(&id) {
                                    if let Some(d) = props.get("device.id").and_then(|v| v.parse().ok()) {
                                        n.device_id = Some(d);
                                    }
                                    if let Some(d) = props.get("card.profile.device").and_then(|v| v.parse().ok()) {
                                        n.profile_device = Some(d);
                                    }
                                }
                            })
                            .param(move |_seq, kind, _index, _next, pod| {
                                let (Some(s), Some(pod)) = (sh.upgrade(), pod) else { return };
                                if kind != ParamType::Props {
                                    return;
                                }
                                let (vols, mute) = parse_props(pod);
                                if let Some(n) = s.borrow_mut().nodes.get_mut(&id) {
                                    if vols.is_some() {
                                        n.volumes = vols;
                                    }
                                    if mute.is_some() {
                                        n.mute = mute;
                                    }
                                }
                            })
                            .register();
                        node.subscribe_params(&[ParamType::Props]);
                        let entry = NodeEntry {
                            proxy: node,
                            _listener: l,
                            name: get("node.name").unwrap_or_default().to_string(),
                            desc: get("node.description").or(get("node.nick")).unwrap_or_default().to_string(),
                            sink,
                            device_id: get("device.id").and_then(|v| v.parse().ok()),
                            profile_device: get("card.profile.device").and_then(|v| v.parse().ok()),
                            volumes: None,
                            mute: None,
                        };
                        shared.borrow_mut().nodes.insert(id, entry);
                    }
                    ObjectType::Device if get("media.class") == Some("Audio/Device") => {
                        let Ok(dev) = reg.bind::<pw::device::Device, _>(g) else { return };
                        let id = g.id;
                        let sh = Rc::downgrade(&shared);
                        let l = dev
                            .add_listener_local()
                            .param(move |_seq, kind, _index, _next, pod| {
                                let (Some(s), Some(pod)) = (sh.upgrade(), pod) else { return };
                                if kind != ParamType::Route {
                                    return;
                                }
                                let Some(r) = parse_route(pod) else { return };
                                if let Some(d) = s.borrow_mut().devices.get_mut(&id) {
                                    d.routes.retain(|x| !(x.device == r.device && x.output == r.output));
                                    d.routes.push(r);
                                }
                            })
                            .register();
                        dev.subscribe_params(&[ParamType::Route]);
                        shared.borrow_mut().devices.insert(id, DeviceEntry { proxy: dev, _listener: l, routes: Vec::new() });
                    }
                    _ => {}
                }
            })
            .global_remove(move |id| {
                if let Some(s) = sh_rm.upgrade() {
                    let mut s = s.borrow_mut();
                    s.nodes.remove(&id);
                    s.devices.remove(&id);
                }
            })
            .register();

        Ok(Audio {
            shared,
            _reg_listener: reg_listener,
            _core_listener: core_listener,
            _registry: registry,
            _core: core,
            _context: context,
            mainloop,
            token: None,
            last: [None, None],
            pending: [None, None],
        })
    }

    fn iterate(&self) {
        self.mainloop.loop_().iterate(pw::loop_::Timeout::None);
    }

    /// Current level of the default device for `t` (None: no default device known yet).
    pub fn level(&self, t: Target) -> Option<Level> {
        let s = self.shared.borrow();
        let name = match t {
            Target::Output => s.default_sink.as_ref()?,
            Target::Input => s.default_source.as_ref()?,
        };
        let n = s.nodes.values().find(|n| &n.name == name && n.sink == (t == Target::Output))?;
        Some(Level { node: n.name.clone(), percent: percent(n.volumes.as_deref()?), muted: n.mute.unwrap_or(false) })
    }

    /// Level to compute the next step from: what we set last if PipeWire hasn't confirmed it yet.
    pub fn current(&self, t: Target) -> Option<Level> {
        match &self.pending[idx(t)] {
            Some((l, at)) if at.elapsed() < PENDING_MAX => Some(l.clone()),
            _ => self.level(t),
        }
    }

    /// Sets volume (percent) and/or mute of the default device for `t`.
    pub fn set(&mut self, t: Target, percent_new: Option<u8>, mute: Option<bool>) -> Result<(), String> {
        {
            let s = self.shared.borrow();
            let name = match t {
                Target::Output => s.default_sink.as_ref(),
                Target::Input => s.default_source.as_ref(),
            }
            .ok_or("no default audio device")?;
            let n = s
                .nodes
                .values()
                .find(|n| &n.name == name && n.sink == (t == Target::Output))
                .ok_or("default audio device not found")?;
            let channels = n.volumes.as_ref().map_or(2, |v| v.len().max(1));
            let mut props = Vec::new();
            if let Some(p) = percent_new {
                props.push(prop(spa::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(vec![linear(p); channels]))));
            }
            if let Some(m) = mute {
                props.push(prop(spa::SPA_PROP_mute, Value::Bool(m)));
            }
            let route = n.device_id.zip(n.profile_device).and_then(|(dev, pd)| {
                let d = s.devices.get(&dev)?;
                let r = d.routes.iter().find(|r| r.device == pd && r.output == n.sink)?;
                Some((d, r.index, r.device))
            });
            match route {
                Some((d, index, device)) => {
                    let obj = Value::Object(Object {
                        type_: spa::SPA_TYPE_OBJECT_ParamRoute,
                        id: spa::SPA_PARAM_Route,
                        properties: vec![
                            prop(spa::SPA_PARAM_ROUTE_index, Value::Int(index)),
                            prop(spa::SPA_PARAM_ROUTE_device, Value::Int(device)),
                            prop(
                                spa::SPA_PARAM_ROUTE_props,
                                Value::Object(Object { type_: spa::SPA_TYPE_OBJECT_Props, id: spa::SPA_PARAM_Route, properties: props }),
                            ),
                            prop(spa::SPA_PARAM_ROUTE_save, Value::Bool(true)),
                        ],
                    });
                    let bytes = serialize(&obj)?;
                    d.proxy.set_param(ParamType::Route, 0, Pod::from_bytes(&bytes).ok_or("pod")?);
                }
                None => {
                    let obj = Value::Object(Object { type_: spa::SPA_TYPE_OBJECT_Props, id: spa::SPA_PARAM_Props, properties: props });
                    let bytes = serialize(&obj)?;
                    n.proxy.set_param(ParamType::Props, 0, Pod::from_bytes(&bytes).ok_or("pod")?);
                }
            }
        }
        // Remember the expected result so the echo from PipeWire shows no second OSD.
        if let Some(mut l) = self.current(t) {
            if let Some(p) = percent_new {
                l.percent = p;
            }
            if let Some(m) = mute {
                l.muted = m;
            }
            self.last[idx(t)] = Some(l.clone());
            self.pending[idx(t)] = Some((l, Instant::now()));
        }
        self.iterate(); // flush now
        Ok(())
    }

    /// Sinks that can play now: a sink on a card needs an active, plugged-in route (the card's
    /// unused HDMI/DP ports have none). Sorted by description.
    pub fn outputs(&self) -> Vec<Output> {
        let s = self.shared.borrow();
        let mut v: Vec<Output> = s
            .nodes
            .values()
            .filter(|n| n.sink)
            .filter(|n| match (n.device_id.and_then(|d| s.devices.get(&d)), n.profile_device) {
                // Hide unplugged ports (ALSA jacks); devices without output routes (Bluetooth
                // until its routes arrive) always show.
                (Some(d), Some(pd)) if d.routes.iter().any(|r| r.output) => d.routes.iter().any(|r| r.output && r.device == pd && r.available),
                _ => true,
            })
            .map(|n| Output {
                name: n.name.clone(),
                desc: if n.desc.is_empty() { n.name.clone() } else { n.desc.clone() },
                default: s.default_sink.as_ref() == Some(&n.name),
            })
            .collect();
        v.sort_by(|a, b| a.desc.cmp(&b.desc));
        v
    }

    /// Makes `name` the default sink (as if picked by the user: WirePlumber remembers it and
    /// moves the streams that follow the default).
    pub fn set_default_output(&mut self, name: &str) -> Result<(), String> {
        {
            let s = self.shared.borrow();
            if !s.nodes.values().any(|n| n.sink && n.name == name) {
                return Err(format!("no audio output {name:?}"));
            }
            let (md, _) = s.metadata.as_ref().ok_or("no PipeWire default metadata")?;
            let value = serde_json::json!({ "name": name }).to_string();
            md.set_property(0, "default.configured.audio.sink", Some("Spa:String:JSON"), Some(&value));
        }
        self.iterate();
        Ok(())
    }

    pub fn default_output(&self) -> Option<String> {
        self.shared.borrow().default_sink.clone()
    }

    pub fn state(&self) -> serde_json::Value {
        json!({ "output": self.level(Target::Output), "input": self.level(Target::Input), "outputs": self.outputs() })
    }
}

/// Connects to PipeWire (failure: audio actions answer `unavailable`, retried later).
pub fn start(app: &mut App) {
    let audio = match Audio::connect() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("luneod: {e}; audio off, retry in 5 s");
            retry_later(app);
            return;
        }
    };
    let fd = LoopFd(audio.mainloop.loop_().fd().as_raw_fd());
    let token = app
        .handle()
        .insert_source(Generic::new(fd, Interest::READ, Mode::Level), |_, _, app: &mut App| {
            let Some(a) = &app.core.audio else { return Ok(PostAction::Remove) };
            a.iterate();
            poll(app);
            Ok(PostAction::Continue)
        })
        .ok();
    app.core.audio = Some(Audio { token, ..audio });
}

fn retry_later(app: &mut App) {
    let _ = app.handle().insert_source(Timer::from_duration(Duration::from_secs(5)), |_, _, app: &mut App| {
        start(app);
        TimeoutAction::Drop
    });
}

/// After PipeWire events: OSD for external changes, reconnect when the daemon went away.
fn poll(app: &mut App) {
    let Some(a) = &mut app.core.audio else { return };
    if a.shared.borrow().dead {
        if let Some(t) = a.token.take() {
            app.handle().remove(t);
        }
        app.core.audio = None;
        retry_later(app);
        return;
    }
    let external = app.core.config.osd.external;
    let mut show = None;
    for t in [Target::Output, Target::Input] {
        let now = a.level(t);
        if let Some((want, at)) = &a.pending[idx(t)] {
            let confirmed = now.as_ref() == Some(want);
            if confirmed || at.elapsed() >= PENDING_MAX {
                a.pending[idx(t)] = None;
            }
            if confirmed || a.pending[idx(t)].is_some() {
                continue; // our own value arrived, or a stale echo of an earlier step
            }
        }
        let prev = &mut a.last[idx(t)];
        if now == *prev {
            continue;
        }
        // First value, or another default device: remember silently.
        let same_node = matches!((&*prev, &now), (Some(p), Some(n)) if p.node == n.node);
        if same_node && let Some(l) = &now {
            show = Some((t, l.percent, l.muted));
        }
        *prev = now;
    }
    if external && let Some((t, percent, muted)) = show {
        app.show_osd(OsdState { kind: t.osd_kind(), value: percent.min(100), muted });
    }
}
