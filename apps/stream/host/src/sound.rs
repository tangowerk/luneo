//! Each device's sound output: a PipeWire null sink named after it, the default output while it streams (luneo-rec takes
//! its monitor). Lives on a thread of its own; a sink goes with its proxy.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;

use pipewire as pw;
use pw::types::ObjectType;

const PREFIX: &str = "luneo-stream-";
const KEY: &str = "default.configured.audio.sink";

enum Cmd {
    /// Device, its name; heard once PipeWire lists the sink.
    Add(String, String, mpsc::Sender<()>),
    /// The device's sink becomes the default output.
    Take(String),
    Remove(String),
    /// Every sink goes; heard when PipeWire knows.
    End(mpsc::Sender<()>),
}

pub struct Sound(pw::channel::Sender<Cmd>);

/// The sink's name.
pub fn node(device: &str) -> String {
    format!("{PREFIX}{device}")
}

impl Sound {
    /// `before`: a file that keeps the default output of before, should this process be killed.
    pub fn start(before: PathBuf) -> Sound {
        let (tx, rx) = pw::channel::channel();
        let run = move || {
            if let Err(e) = run(rx, before) {
                eprintln!("luneo-stream: no sound: {e}");
            }
        };
        let _ = std::thread::Builder::new().name("sound".into()).spawn(run);
        Sound(tx)
    }

    /// Makes the device's sink; the receiver hears when it is there, or ends without a word when there is no sound.
    pub fn add(&self, device: &str, name: &str) -> mpsc::Receiver<()> {
        let (tx, rx) = mpsc::channel();
        let _ = self.0.send(Cmd::Add(device.into(), name.into(), tx));
        rx
    }

    pub fn take(&self, device: &str) {
        let _ = self.0.send(Cmd::Take(device.into()));
    }

    pub fn remove(&self, device: &str) {
        let _ = self.0.send(Cmd::Remove(device.into()));
    }

    /// Puts everything back; waits a moment for it.
    pub fn end(&self) {
        let (tx, rx) = mpsc::channel();
        if self.0.send(Cmd::End(tx)).is_ok() {
            let _ = rx.recv_timeout(std::time::Duration::from_secs(1));
        }
    }
}

#[derive(Default)]
struct State {
    sinks: HashMap<String, pw::node::Node>,
    waiting: HashMap<String, mpsc::Sender<()>>,
    metadata: Option<(pw::metadata::Metadata, pw::metadata::MetadataListener)>,
    /// The default output now.
    current: Option<String>,
    /// The one the last device's gives back to.
    before: Option<String>,
    file: PathBuf,
    ending: Option<mpsc::Sender<()>>,
}

impl State {
    fn set(&self, name: &str) {
        // A test guest never touches the real default.
        if std::env::var_os("LUNEO_GUEST").is_some() {
            return;
        }
        if let Some((md, _)) = &self.metadata {
            md.set_property(0, KEY, Some("Spa:String:JSON"), Some(&serde_json::json!({ "name": name }).to_string()));
        }
    }

    fn take(&mut self, device: &str) {
        if !self.sinks.contains_key(device) {
            return;
        }
        if let Some(c) = self.current.clone().filter(|c| !c.starts_with(PREFIX)) {
            let _ = std::fs::write(&self.file, &c);
            self.before = Some(c);
        }
        self.set(&node(device));
    }

    /// The default goes to another device's sink, else to the one before.
    fn remove(&mut self, device: &str) {
        self.waiting.remove(&node(device));
        let Some(gone) = self.sinks.remove(device) else { return };
        let back = self.sinks.keys().next().map(|d| node(d)).or(self.before.clone());
        if let Some(b) = back.filter(|_| self.current.as_deref() == Some(&*node(device))) {
            self.set(&b);
        }
        drop(gone);
        if self.sinks.is_empty() {
            self.before = None;
            let _ = std::fs::remove_file(&self.file);
        }
    }
}

fn run(cmds: pw::channel::Receiver<Cmd>, file: PathBuf) -> Result<(), String> {
    let e = |e: pw::Error| format!("pipewire: {e}");
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(e)?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(e)?;
    let core = context.connect_rc(None).map_err(e)?;
    let registry = core.get_registry_rc().map_err(e)?;
    // Left by one that was killed: its sink was the default, the user's own comes back.
    let left = std::fs::read_to_string(&file).ok().filter(|s| !s.is_empty());
    let state = Rc::new(RefCell::new(State { file, ..Default::default() }));

    let (l, s) = (mainloop.clone(), state.clone());
    let _core = core
        .add_listener_local()
        .done(move |_, _| {
            if let Some(tx) = s.borrow_mut().ending.take() {
                let _ = tx.send(());
            }
        })
        .error(move |id, _, res, msg| {
            // -2: a call on something that went away meanwhile.
            if id == pw::core::PW_ID_CORE && res != -2 {
                eprintln!("luneo-stream: pipewire: {msg}");
                l.quit();
            }
        })
        .register();

    let (reg, s) = (registry.downgrade(), Rc::downgrade(&state));
    let _registry = registry
        .add_listener_local()
        .global(move |g| {
            let (Some(reg), Some(state)) = (reg.upgrade(), s.upgrade()) else { return };
            let get = |k: &str| g.props.and_then(|p| p.get(k));
            match g.type_ {
                ObjectType::Node => {
                    if let Some(tx) = get("node.name").and_then(|n| state.borrow_mut().waiting.remove(n)) {
                        let _ = tx.send(());
                    }
                }
                ObjectType::Metadata if get("metadata.name") == Some("default") => {
                    let Ok(md) = reg.bind::<pw::metadata::Metadata, _>(g) else { return };
                    let s = Rc::downgrade(&state);
                    let l = md
                        .add_listener_local()
                        .property(move |subject, key, _, value| {
                            if let (0, Some("default.audio.sink"), Some(s)) = (subject, key, s.upgrade()) {
                                s.borrow_mut().current = value.and_then(|v| serde_json::from_str::<serde_json::Value>(v).ok()?["name"].as_str().map(String::from));
                            }
                            0
                        })
                        .register();
                    let mut st = state.borrow_mut();
                    st.metadata = Some((md, l));
                    if let Some(n) = &left {
                        st.set(n);
                        let _ = std::fs::remove_file(&st.file);
                    }
                }
                _ => {}
            }
        })
        .register();

    let s = state.clone();
    let c = core.clone();
    let _cmds = cmds.attach(mainloop.loop_(), move |cmd| {
        let mut st = s.borrow_mut();
        match cmd {
            Cmd::Add(device, name, tx) => {
                st.remove(&device);
                let node_name = node(&device);
                let props = pw::properties::properties! {
                    "factory.name" => "support.null-audio-sink",
                    "node.name" => node_name.as_str(),
                    "node.description" => format!("{name} (Moonlight)").as_str(),
                    "media.class" => "Audio/Sink",
                    "audio.position" => "FL,FR",
                    "object.linger" => "false",
                    "monitor.channel-volumes" => "true",
                    // Never chosen by WirePlumber on its own: `take` makes it the default.
                    "priority.session" => "0",
                    "priority.driver" => "0",
                };
                match c.create_object::<pw::node::Node>("adapter", &props) {
                    Ok(n) => {
                        st.sinks.insert(device, n);
                        st.waiting.insert(node_name, tx);
                    }
                    Err(e) => eprintln!("luneo-stream: sound output for {name}: {e}"),
                }
            }
            Cmd::Take(device) => st.take(&device),
            Cmd::Remove(device) => st.remove(&device),
            Cmd::End(tx) => {
                for d in st.sinks.keys().cloned().collect::<Vec<_>>() {
                    st.remove(&d);
                }
                st.ending = Some(tx);
                let _ = c.sync(0);
            }
        }
    });
    mainloop.run();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// Needs a PipeWire of its own with a "default" metadata object (PIPEWIRE_RUNTIME_DIR), never the user's; nobody there
    /// turns the wanted default into the real one, so the test does with `pw-metadata`.
    #[test]
    #[ignore]
    fn gives_the_default_output_back() {
        assert!(std::env::var_os("PIPEWIRE_RUNTIME_DIR").is_some(), "a PipeWire of its own");
        let pw = |args: &[&str]| String::from_utf8(std::process::Command::new("pw-metadata").args(args).output().unwrap().stdout).unwrap();
        let wanted = || pw(&["0", KEY]);
        let real = |n: &str| {
            pw(&["0", "default.audio.sink", &format!("{{\"name\":\"{n}\"}}"), "Spa:String:JSON"]);
            std::thread::sleep(Duration::from_millis(200));
        };
        let file = std::env::temp_dir().join(format!("luneo-output-{}", std::process::id()));
        real("speaker");
        let s = Sound::start(file.clone());
        std::thread::sleep(Duration::from_millis(300));
        for d in ["a", "b"] {
            s.add(d, "TV").recv_timeout(Duration::from_secs(2)).expect("a sink");
            s.take(d);
            std::thread::sleep(Duration::from_millis(200));
            assert!(wanted().contains(&node(d)), "{}", wanted());
            real(&node(d));
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "speaker");
        s.remove("b");
        std::thread::sleep(Duration::from_millis(200));
        assert!(wanted().contains("luneo-stream-a"), "the other device's");
        real("luneo-stream-a");
        s.end();
        std::thread::sleep(Duration::from_millis(200));
        assert!(wanted().contains("speaker") && !file.exists(), "{}", wanted());
        // Killed while streaming: the next one gives it back.
        pw(&["0", KEY, "{\"name\":\"luneo-stream-a\"}", "Spa:String:JSON"]);
        std::fs::write(&file, "speaker").unwrap();
        let _again = Sound::start(file.clone());
        std::thread::sleep(Duration::from_millis(400));
        assert!(wanted().contains("speaker") && !file.exists(), "{}", wanted());
    }
}
