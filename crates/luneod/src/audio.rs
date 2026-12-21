//! Native PipeWire connection: volume and mute of sinks, sources and app streams, read and
//! set; default devices; moving a stream to another sink (M11c).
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

/// A sink (output picker) or source (input picker).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Output {
    pub name: String,
    pub desc: String,
    pub default: bool,
    /// None until PipeWire sent the node's Props.
    pub percent: Option<u8>,
    pub muted: bool,
}

/// An app playing sound (`Stream/Output/Audio`).
#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Stream {
    pub id: u32,
    /// `application.name` (else the node name).
    pub app: String,
    /// `media.name`: what it plays ("Playback", a tab title …).
    pub media: String,
    /// Icon name for the icon theme (`application.icon-name`), if any.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub icon: String,
    /// Node name of the sink it plays on (None: not linked yet).
    pub output: Option<String>,
    /// Pinned to that output (else it follows the default).
    pub pinned: bool,
    pub percent: Option<u8>,
    pub muted: bool,
    /// The process that made it (`application.process.id`, else the client's pid).
    #[serde(skip)]
    pub pid: Option<u32>,
}

/// Node names of the test monitors' own sinks (B-211): never offered as outputs.
pub const TEST_SINK_PREFIX: &str = "luneo-test-sink.";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Class {
    Sink,
    Source,
    Stream,
}

impl Class {
    fn of(t: Target) -> Class {
        match t {
            Target::Output => Class::Sink,
            Target::Input => Class::Source,
        }
    }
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
    class: Class,
    /// `object.serial` (what `target.object` names).
    serial: Option<String>,
    /// `client.id`: the PipeWire client that made the node (its process id is in `Shared::clients`).
    client: Option<u32>,
    /// Streams: `application.name`, `media.name`, `application.icon-name`.
    app: String,
    media: String,
    icon: String,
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
    /// The route's own mute: what is heard (and what wpctl shows); a node's Props can disagree
    /// (a USB adapter's node said muted while it played).
    mute: Option<bool>,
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
    /// Stream id → sink serial or name it is pinned to (`target.object` metadata).
    targets: HashMap<u32, String>,
    /// Links: output node id → input node id (which sink a stream plays on).
    links: HashMap<u32, (u32, u32)>,
    /// Client id → process id (`application.process.id`, else `pipewire.sec.pid`).
    clients: HashMap<u32, u32>,
    /// Bumped on every change the audio mode shows.
    seq: u64,
    /// Values set on a node (by id) that PipeWire has not echoed yet: (percent, mute, when).
    /// Reads show them meanwhile, so quick steps (key repeat) build on each other.
    node_pending: HashMap<u32, (Option<u8>, Option<bool>, Instant)>,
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
    /// `Shared::seq` last shown.
    seen: u64,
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
        mute: obj.find_prop(Id(spa::SPA_PARAM_ROUTE_props)).and_then(|p| parse_props(p.value()).1),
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
    /// PipeWire core on luneod's loop (dictation opens its capture stream there).
    pub fn core(&self) -> &pw::core::CoreRc {
        &self._core
    }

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
                // ENOENT ("unknown resource"): a call on an object the daemon already removed,
                // e.g. a capture stream whose target went away (WirePlumber destroys it); the
                // connection itself is fine.
                if id == pw::core::PW_ID_CORE && res != -2 {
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
                                let mut s = s.borrow_mut();
                                s.seq += 1;
                                if subject != 0 {
                                    match (key, value) {
                                        (Some("target.object"), Some(v)) => {
                                            s.targets.insert(subject, v.trim_matches('"').to_string());
                                        }
                                        (Some("target.object") | None, None) => {
                                            s.targets.remove(&subject);
                                        }
                                        _ => {}
                                    }
                                    return 0;
                                }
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
                    ObjectType::Client => {
                        if let Some(pid) = get("application.process.id").or(get("pipewire.sec.pid")).and_then(|v| v.parse().ok()) {
                            shared.borrow_mut().clients.insert(g.id, pid);
                        }
                    }
                    ObjectType::Link => {
                        let num = |k: &str| get(k).and_then(|v| v.parse::<u32>().ok());
                        if let (Some(o), Some(i)) = (num("link.output.node"), num("link.input.node")) {
                            let mut s = shared.borrow_mut();
                            s.links.insert(g.id, (o, i));
                            s.seq += 1;
                        }
                    }
                    ObjectType::Node => {
                        let class = match get("media.class") {
                            Some("Audio/Sink") => Class::Sink,
                            Some("Audio/Source") => Class::Source,
                            Some("Stream/Output/Audio") => Class::Stream,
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
                                let mut s = s.borrow_mut();
                                s.seq += 1;
                                if let Some(n) = s.nodes.get_mut(&id) {
                                    if let Some(m) = props.get("media.name") {
                                        n.media = m.to_string();
                                    }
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
                                let mut s = s.borrow_mut();
                                s.seq += 1;
                                if let Some(n) = s.nodes.get_mut(&id) {
                                    if vols.is_some() {
                                        n.volumes = vols;
                                    }
                                    if mute.is_some() {
                                        n.mute = mute;
                                    }
                                }
                                // Our own value arrived: reads show PipeWire's again.
                                let now = s.nodes.get(&id).map(|n| (n.volumes.as_deref().map(percent), Some(Audio::muted(&s, n))));
                                if let (Some((p, m)), Some((wp, wm, _))) = (now, s.node_pending.get(&id))
                                    && wp.is_none_or(|w| p == Some(w))
                                    && wm.is_none_or(|w| m == Some(w))
                                {
                                    s.node_pending.remove(&id);
                                }
                            })
                            .register();
                        node.subscribe_params(&[ParamType::Props]);
                        let entry = NodeEntry {
                            proxy: node,
                            _listener: l,
                            name: get("node.name").unwrap_or_default().to_string(),
                            desc: get("node.description").or(get("node.nick")).unwrap_or_default().to_string(),
                            class,
                            serial: get("object.serial").map(str::to_string),
                            client: get("client.id").and_then(|v| v.parse().ok()),
                            app: get("application.name").or(get("node.name")).unwrap_or_default().to_string(),
                            media: get("media.name").unwrap_or_default().to_string(),
                            icon: get("application.icon-name").unwrap_or_default().to_string(),
                            device_id: get("device.id").and_then(|v| v.parse().ok()),
                            profile_device: get("card.profile.device").and_then(|v| v.parse().ok()),
                            volumes: None,
                            mute: None,
                        };
                        let mut s = shared.borrow_mut();
                        s.nodes.insert(id, entry);
                        s.seq += 1;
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
                    s.links.remove(&id);
                    s.clients.remove(&id);
                    s.targets.remove(&id);
                    s.seq += 1;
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
            seen: 0,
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
        let n = s.nodes.values().find(|n| &n.name == name && n.class == Class::of(t))?;
        Some(Level { node: n.name.clone(), percent: percent(n.volumes.as_deref()?), muted: Self::muted(&s, n) })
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
        let id = {
            let s = self.shared.borrow();
            let name = match t {
                Target::Output => s.default_sink.as_ref(),
                Target::Input => s.default_source.as_ref(),
            }
            .ok_or("no default audio device")?;
            *s.nodes.iter().find(|(_, n)| &n.name == name && n.class == Class::of(t)).ok_or("default audio device not found")?.0
        };
        self.set_raw(id, percent_new, mute)?;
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

    /// Sets volume and/or mute of node `id`: on the device's active route when the node has
    /// one (sinks and sources of a card), else on the node's Props (streams, virtual devices).
    fn set_raw(&self, id: u32, percent_new: Option<u8>, mute: Option<bool>) -> Result<(), String> {
        {
            let mut s = self.shared.borrow_mut();
            let old = s.node_pending.get(&id).filter(|p| p.2.elapsed() < PENDING_MAX).copied();
            let entry = (percent_new.or(old.and_then(|o| o.0)), mute.or(old.and_then(|o| o.1)), Instant::now());
            s.node_pending.insert(id, entry);
        }
        let s = self.shared.borrow();
        let n = s.nodes.get(&id).ok_or("audio node is gone")?;
        let channels = n.volumes.as_ref().map_or(2, |v| v.len().max(1));
        let mut props = Vec::new();
        if let Some(p) = percent_new {
            props.push(prop(spa::SPA_PROP_channelVolumes, Value::ValueArray(ValueArray::Float(vec![linear(p); channels]))));
        }
        if let Some(m) = mute {
            props.push(prop(spa::SPA_PROP_mute, Value::Bool(m)));
        }
        let route = n.device_id.zip(n.profile_device).filter(|_| n.class != Class::Stream).and_then(|(dev, pd)| {
            let d = s.devices.get(&dev)?;
            let r = d.routes.iter().find(|r| r.device == pd && r.output == (n.class == Class::Sink))?;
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
        Ok(())
    }

    /// Whether a node is muted: its device's active route decides when it has one.
    fn muted(s: &Shared, n: &NodeEntry) -> bool {
        let route = n.device_id.zip(n.profile_device).filter(|_| n.class != Class::Stream).and_then(|(dev, pd)| {
            s.devices.get(&dev)?.routes.iter().find(|r| r.device == pd && r.output == (n.class == Class::Sink))?.mute
        });
        route.or(n.mute).unwrap_or(false)
    }

    /// (percent, muted) of node `n` (id `id`) as reads show it: a value we set and PipeWire
    /// has not echoed yet wins.
    fn shown(s: &Shared, id: u32, n: &NodeEntry) -> (Option<u8>, bool) {
        let (mut p, mut m) = (n.volumes.as_deref().map(percent), Self::muted(s, n));
        if let Some((wp, wm, at)) = s.node_pending.get(&id)
            && at.elapsed() < PENDING_MAX
        {
            p = wp.or(p);
            m = wm.unwrap_or(m);
        }
        (p, m)
    }

    /// Node id of a sink or source by node name.
    fn device_id(&self, name: &str, input: bool) -> Option<u32> {
        let class = if input { Class::Source } else { Class::Sink };
        self.shared.borrow().nodes.iter().find(|(_, n)| n.class == class && n.name == name).map(|(id, _)| *id)
    }

    /// Volume and mute of a sink or source by name (`input`: a source).
    pub fn device_level(&self, name: &str, input: bool) -> Option<Level> {
        let id = self.device_id(name, input)?;
        let s = self.shared.borrow();
        let n = s.nodes.get(&id)?;
        let (p, muted) = Self::shown(&s, id, n);
        Some(Level { node: n.name.clone(), percent: p?, muted })
    }

    /// Sets volume and/or mute of a sink or source by name (not necessarily the default).
    pub fn set_device(&mut self, name: &str, input: bool, percent_new: Option<u8>, mute: Option<bool>) -> Result<(), String> {
        crate::guest_gate("audio.pipewire")?;
        let t = if input { Target::Input } else { Target::Output };
        let is_default = {
            let s = self.shared.borrow();
            let d = if input { &s.default_source } else { &s.default_sink };
            d.as_deref() == Some(name)
        };
        if is_default {
            return self.set(t, percent_new, mute);
        }
        let id = self.device_id(name, input).ok_or_else(|| format!("no audio {} {name:?}", if input { "input" } else { "output" }))?;
        self.set_raw(id, percent_new, mute)?;
        self.iterate();
        Ok(())
    }

    /// Where the visualizer listens: the `object.serial` of a stream made by process `pid` (or a
    /// child of it: Chrome plays through its audio service); without a pid one of an app named
    /// like `name`; failing that the default sink's monitor. The bool says "capture a sink" (`stream.capture.sink`).
    pub fn viz_target(&self, pid: Option<u32>, name: &str) -> Option<(String, bool)> {
        let s = self.shared.borrow();
        let linked = |id: u32| s.links.values().any(|(o, _)| *o == id);
        let streams = || s.nodes.iter().filter(|(_, n)| n.class == Class::Stream && n.serial.is_some());
        let descends = |child: u32, root: u32| {
            let mut p = child;
            for _ in 0..8 {
                if p == root {
                    return true;
                }
                let Ok(st) = std::fs::read_to_string(format!("/proc/{p}/stat")) else { return false };
                // Field 4 (ppid) after the parenthesised comm, which may hold spaces.
                let Some(pp) = st.rsplit_once(')').and_then(|(_, r)| r.split_whitespace().nth(1)).and_then(|v| v.parse().ok()) else {
                    return false;
                };
                if pp <= 1 {
                    return false;
                }
                p = pp;
            }
            false
        };
        let pick = |want: &dyn Fn(&NodeEntry) -> bool| {
            let mut v: Vec<(&u32, &NodeEntry)> = streams().filter(|(_, n)| want(n)).collect();
            v.sort_by_key(|(id, _)| (!linked(**id), **id));
            v.first().and_then(|(_, n)| n.serial.clone())
        };
        if let Some(pid) = pid
            && let Some(serial) = pick(&|n| n.client.and_then(|c| s.clients.get(&c)).is_some_and(|&p| descends(p, pid)))
        {
            return Some((serial, false));
        }
        let nl = name.to_lowercase();
        if pid.is_none()
            && !nl.is_empty()
            && let Some(serial) = pick(&|n| {
                let a = n.app.to_lowercase();
                !a.is_empty() && (a.contains(&nl) || nl.contains(&a))
            })
        {
            return Some((serial, false));
        }
        s.default_sink.clone().map(|n| (n, true))
    }

    /// Apps playing sound, by app name.
    pub fn streams(&self) -> Vec<Stream> {
        let s = self.shared.borrow();
        let sink_of = |id: u32| -> Option<String> {
            s.links.values().filter(|(o, _)| *o == id).find_map(|(_, i)| s.nodes.get(i).filter(|n| n.class == Class::Sink).map(|n| n.name.clone()))
        };
        let mut v: Vec<Stream> = s
            .nodes
            .iter()
            .filter(|(_, n)| n.class == Class::Stream)
            .map(|(id, n)| {
                let (percent, muted) = Self::shown(&s, *id, n);
                Stream {
                    id: *id,
                    app: n.app.clone(),
                    media: n.media.clone(),
                    icon: n.icon.clone(),
                    output: sink_of(*id),
                    pinned: s.targets.contains_key(id),
                    percent,
                    muted,
                    pid: n.client.and_then(|c| s.clients.get(&c).copied()),
                }
            })
            .collect();
        v.sort_by_key(|a| (a.app.to_lowercase(), a.id));
        v
    }

    /// The stream for `q`: its id, or its app name (whole or a unique part; several streams
    /// of one app count as one when they all match the same app).
    pub fn find_streams(&self, q: &str) -> Result<Vec<Stream>, String> {
        let all = self.streams();
        if let Ok(id) = q.trim().parse::<u32>() {
            return all.into_iter().find(|s| s.id == id).map(|s| vec![s]).ok_or_else(|| format!("no app stream {id}"));
        }
        let ql = q.trim().to_lowercase();
        if ql.is_empty() {
            return Err("no app given".into());
        }
        let exact: Vec<Stream> = all.iter().filter(|s| s.app.to_lowercase() == ql).cloned().collect();
        if !exact.is_empty() {
            return Ok(exact);
        }
        let hits: Vec<Stream> = all.iter().filter(|s| s.app.to_lowercase().contains(&ql) || s.media.to_lowercase().contains(&ql)).cloned().collect();
        let mut apps: Vec<&str> = hits.iter().map(|s| s.app.as_str()).collect();
        apps.dedup();
        match apps.len() {
            0 => {
                let names: Vec<&str> = all.iter().map(|s| s.app.as_str()).collect();
                Err(format!("no app {q:?} playing sound (playing: {})", if names.is_empty() { "none".into() } else { names.join(", ") }))
            }
            1 => Ok(hits),
            _ => Err(format!("{q:?} matches {}: be more specific or give the stream id", apps.join(", "))),
        }
    }

    /// Sets volume and/or mute of app streams.
    pub fn set_streams(&mut self, ids: &[u32], percent_new: Option<u8>, mute: Option<bool>) -> Result<(), String> {
        crate::guest_gate("audio.pipewire")?;
        for id in ids {
            self.set_raw(*id, percent_new, mute)?;
        }
        self.iterate();
        Ok(())
    }

    /// Plays stream `id` on sink `output` (None: back to following the default output).
    pub fn move_stream(&mut self, id: u32, output: Option<&str>) -> Result<(), String> {
        crate::guest_gate("audio.pipewire")?;
        self.retarget(id, output)
    }

    /// [`Self::move_stream`] without the guest gate: a test monitor's streams onto its own sink
    /// (never the person's speakers).
    pub fn retarget(&mut self, id: u32, output: Option<&str>) -> Result<(), String> {
        {
            let s = self.shared.borrow();
            let (md, _) = s.metadata.as_ref().ok_or("no PipeWire default metadata")?;
            match output {
                Some(name) => {
                    let n = s.nodes.values().find(|n| n.class == Class::Sink && n.name == name).ok_or_else(|| format!("no audio output {name:?}"))?;
                    let serial = n.serial.clone().ok_or("output has no serial")?;
                    md.set_property(id, "target.object", Some("Spa:Id"), Some(&serial));
                }
                None => {
                    md.set_property(id, "target.object", None, None);
                    md.set_property(id, "target.node", None, None);
                }
            }
        }
        self.iterate();
        Ok(())
    }

    /// Sources that can record now (unplugged jacks hidden), sorted by description.
    pub fn inputs(&self) -> Vec<Output> {
        self.devices(Class::Source)
    }

    /// Makes `name` the default source.
    pub fn set_default_input(&mut self, name: &str) -> Result<(), String> {
        crate::guest_gate("audio.pipewire")?;
        {
            let s = self.shared.borrow();
            if !s.nodes.values().any(|n| n.class == Class::Source && n.name == name) {
                return Err(format!("no audio input {name:?}"));
            }
            let (md, _) = s.metadata.as_ref().ok_or("no PipeWire default metadata")?;
            let value = serde_json::json!({ "name": name }).to_string();
            md.set_property(0, "default.configured.audio.source", Some("Spa:String:JSON"), Some(&value));
        }
        self.iterate();
        Ok(())
    }

    pub fn default_input(&self) -> Option<String> {
        self.shared.borrow().default_source.clone()
    }

    /// Something the audio mode shows changed since the last call.
    pub fn take_changed(&mut self) -> bool {
        let seq = self.shared.borrow().seq;
        let changed = seq != self.seen;
        self.seen = seq;
        changed
    }

    /// Sinks that can play now: a sink on a card needs an active, plugged-in route (the card's
    /// unused HDMI/DP ports have none). Sorted by description.
    pub fn outputs(&self) -> Vec<Output> {
        self.devices(Class::Sink)
    }

    fn devices(&self, class: Class) -> Vec<Output> {
        let s = self.shared.borrow();
        let out = class == Class::Sink;
        let default = if out { &s.default_sink } else { &s.default_source };
        let mut v: Vec<Output> = s
            .nodes
            .iter()
            .filter(|(_, n)| n.class == class && !n.name.starts_with(TEST_SINK_PREFIX))
            .filter(|(_, n)| match (n.device_id.and_then(|d| s.devices.get(&d)), n.profile_device) {
                // Hide unplugged ports (ALSA jacks); devices without routes in that direction
                // (Bluetooth until its routes arrive) always show.
                (Some(d), Some(pd)) if d.routes.iter().any(|r| r.output == out) => {
                    d.routes.iter().any(|r| r.output == out && r.device == pd && r.available)
                }
                _ => true,
            })
            .map(|(id, n)| {
                let (percent, muted) = Self::shown(&s, *id, n);
                Output {
                    name: n.name.clone(),
                    desc: if n.desc.is_empty() { n.name.clone() } else { n.desc.clone() },
                    default: default.as_ref() == Some(&n.name),
                    percent,
                    muted,
                }
            })
            .collect();
        v.sort_by(|a, b| a.desc.cmp(&b.desc));
        v
    }

    /// Makes `name` the default sink (as if picked by the user: WirePlumber remembers it and
    /// moves the streams that follow the default).
    pub fn set_default_output(&mut self, name: &str) -> Result<(), String> {
        crate::guest_gate("audio.pipewire")?;
        {
            let s = self.shared.borrow();
            if !s.nodes.values().any(|n| n.class == Class::Sink && n.name == name) {
                return Err(format!("no audio output {name:?}"));
            }
            let (md, _) = s.metadata.as_ref().ok_or("no PipeWire default metadata")?;
            let value = serde_json::json!({ "name": name }).to_string();
            md.set_property(0, "default.configured.audio.sink", Some("Spa:String:JSON"), Some(&value));
        }
        self.iterate();
        Ok(())
    }

    /// The serial a stream is pinned to (`target.object`), if any.
    pub fn target_of(&self, id: u32) -> Option<String> {
        self.shared.borrow().targets.get(&id).cloned()
    }

    /// Sink `name`'s `object.serial` (what `target.object` names), once PipeWire listed it.
    pub fn sink_serial(&self, name: &str) -> Option<String> {
        self.shared.borrow().nodes.values().find(|n| n.class == Class::Sink && n.name == name).and_then(|n| n.serial.clone())
    }

    /// A silent sink of luneod's own (`support.null-audio-sink`): a test monitor's programs play
    /// there (B-211). It lives as long as the returned node proxy and this connection.
    pub fn null_sink(&self, name: &str, desc: &str) -> Result<pw::node::Node, String> {
        let props = pw::properties::properties! {
            "factory.name" => "support.null-audio-sink",
            "media.class" => "Audio/Sink",
            "node.name" => name,
            "node.description" => desc,
            "audio.position" => "[ FL FR ]",
            "node.virtual" => "true",
            "priority.session" => "1",
            "priority.driver" => "1",
            "object.linger" => "false",
            "monitor.channel-volumes" => "true",
        };
        let node = self._core.create_object::<pw::node::Node>("adapter", &props).map_err(|e| format!("null sink {name}: {e}"))?;
        self.iterate();
        Ok(node)
    }

    pub fn default_output(&self) -> Option<String> {
        self.shared.borrow().default_sink.clone()
    }

    pub fn state(&self) -> serde_json::Value {
        json!({
            "output": self.level(Target::Output),
            "input": self.level(Target::Input),
            "outputs": self.outputs(),
            "inputs": self.inputs(),
            "streams": self.streams(),
        })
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
            crate::viz::after_audio(app);
            Ok(PostAction::Continue)
        })
        .ok();
    app.core.audio = Some(Audio { token, ..audio });
    crate::capture::testsound::sync(app);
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
        crate::capture::testsound::audio_lost(app);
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
    let changed = a.take_changed();
    if external && let Some((t, percent, muted)) = show {
        app.show_osd(OsdState { kind: t.osd_kind(), value: percent.min(100), muted });
    }
    if changed {
        crate::palette::audio_changed(app);
        crate::frame::touch(app);
        crate::capture::testsound::route(app);
    }
}
