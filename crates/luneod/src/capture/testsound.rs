//! Sound of the agents' test monitors (B-211 step 4): each test monitor has a silent sink of its
//! own (`support.null-audio-sink`, made by luneod, gone with it). Every stream of a program
//! started there (a process below the monitor's claimed ones) is pinned to that sink, so nothing
//! reaches the person's speakers. The PiP's speaker button plays the sink on the default output
//! (a `pw-loopback` from its monitor); recordings of the test monitor always take its sound.

use std::process::{Child, Stdio};

use serde_json::{Value as Json, json};

use crate::app::App;
use crate::audio::TEST_SINK_PREFIX;

/// A test monitor's sink.
struct Sink {
    monitor: String,
    /// The node proxy: dropping it removes the sink.
    _node: pipewire::node::Node,
    /// The loopback to the default output while the speaker is on.
    speaker: Option<Child>,
}

impl Drop for Sink {
    fn drop(&mut self) {
        if let Some(mut c) = self.speaker.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

#[derive(Default)]
pub struct State {
    sinks: Vec<Sink>,
    /// Streams moved, for introspect.
    moved: u64,
}

/// The node name of test monitor `monitor`'s sink.
pub fn sink_name(monitor: &str) -> String {
    format!("{TEST_SINK_PREFIX}{monitor}")
}

/// Test monitor `monitor`'s sink if it exists (recordings take its sound).
pub fn sink_of(app: &App, monitor: &str) -> Option<String> {
    app.cap.testsound.sinks.iter().any(|s| s.monitor == monitor).then(|| sink_name(monitor))
}

/// Whether test monitor `monitor` plays on the person's speakers.
pub fn speaker(app: &App, monitor: &str) -> bool {
    app.cap.testsound.sinks.iter().any(|s| s.monitor == monitor && s.speaker.is_some())
}

/// Sinks for the test monitors there are, none for those gone; then their streams.
pub fn sync(app: &mut App) {
    let mons: Vec<String> = app.cap.testmon.mons.iter().map(|m| m.name.clone()).collect();
    app.cap.testsound.sinks.retain(|s| mons.contains(&s.monitor));
    for m in &mons {
        if app.cap.testsound.sinks.iter().any(|s| &s.monitor == m) {
            continue;
        }
        let Some(audio) = app.core.audio.as_ref() else { return };
        match audio.null_sink(&sink_name(m), &format!("luneo test monitor {m}")) {
            Ok(node) => app.cap.testsound.sinks.push(Sink { monitor: m.clone(), _node: node, speaker: None }),
            Err(e) => eprintln!("luneod: {e}"),
        }
    }
    route(app);
}

/// PipeWire went away: the sinks went with it (made again on the next connection).
pub fn audio_lost(app: &mut App) {
    app.cap.testsound.sinks.clear();
}

/// Pins every stream of a test monitor's programs to its sink.
pub fn route(app: &mut App) {
    if app.cap.testsound.sinks.is_empty() {
        return;
    }
    let Some(audio) = app.core.audio.as_ref() else { return };
    // Each monitor's processes and its sink's serial (a new sink has none until PipeWire lists it).
    let mons: Vec<(Vec<u32>, String, String)> = app
        .cap
        .testsound
        .sinks
        .iter()
        .filter_map(|s| {
            let m = app.cap.testmon.mons.iter().find(|m| m.name == s.monitor)?;
            let name = sink_name(&s.monitor);
            let serial = audio.sink_serial(&name)?;
            Some((m.pids.clone(), name, serial))
        })
        .filter(|(pids, ..)| !pids.is_empty())
        .collect();
    if mons.is_empty() {
        return;
    }
    let mut moves = Vec::new();
    for st in audio.streams() {
        let Some(pid) = st.pid else { continue };
        let Some((_, name, serial)) = mons.iter().find(|(pids, ..)| pids.iter().any(|root| descends(pid, *root))) else { continue };
        if audio.target_of(st.id).as_deref() != Some(serial.as_str()) {
            moves.push((st.id, name.clone()));
        }
    }
    let Some(audio) = app.core.audio.as_mut() else { return };
    for (id, name) in moves {
        match audio.retarget(id, Some(&name)) {
            Ok(()) => app.cap.testsound.moved += 1,
            Err(e) => eprintln!("luneod: test sound: stream {id}: {e}"),
        }
    }
}

/// Whether process `child` is `root` or below it.
fn descends(child: u32, root: u32) -> bool {
    let mut p = child;
    for _ in 0..32 {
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
}

/// The PiP's speaker button: test monitor `monitor`'s sound on the default output, or silent.
pub fn set_speaker(app: &mut App, monitor: &str, on: bool) -> Result<(), String> {
    if on {
        // The person's real speakers: never from a guest unless allowed.
        crate::guest_gate("audio.testsound.speaker")?;
    }
    let s = app.cap.testsound.sinks.iter_mut().find(|s| s.monitor == monitor).ok_or("this test monitor has no sound")?;
    if on == s.speaker.is_some() {
        return Ok(());
    }
    if let Some(mut c) = s.speaker.take() {
        let _ = c.kill();
        let _ = c.wait();
        return Ok(());
    }
    let sink = sink_name(monitor);
    let child = crate::spawn::command("pw-loopback")
        .arg("--capture-props")
        .arg(format!("stream.capture.sink=true target.object={sink} node.name=luneo-test-speaker-in.{monitor} node.dont-reconnect=true"))
        .arg("--playback-props")
        .arg(format!("node.name=luneo-test-speaker.{monitor} node.description=\"luneo test monitor {monitor}\" media.role=Game"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("pw-loopback: {e}"))?;
    s.speaker = Some(child);
    Ok(())
}

pub fn state(app: &App, monitor: &str) -> Json {
    match app.cap.testsound.sinks.iter().find(|s| s.monitor == monitor) {
        Some(s) => json!({ "sink": sink_name(monitor), "speaker": s.speaker.is_some() }),
        None => Json::Null,
    }
}

pub fn summary(app: &App) -> Json {
    json!({ "sinks": app.cap.testsound.sinks.len(), "moved": app.cap.testsound.moved })
}
