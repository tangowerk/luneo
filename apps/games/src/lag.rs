//! `luneo-games lag`: how much later than a monitor the TV set shows a change, seen by a high-speed camera.
//!
//! Both screens have a window with a patch. First they light up in turns, so that the camera picture tells where each of
//! them is; then both change with the same commit, at random times, and the camera says when the light came (`measure`).
//! A patch is a surface of one pixel, so a change costs the same on both and nothing is drawn for it.

mod camera;
mod measure;

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use calloop::EventLoop;
use calloop::timer::{TimeoutAction, Timer};
use luneo_kit::draw::ui;
use luneo_render::theme::{FONT_FILES, Theme};
use luneo_render::{Canvas, Renderer, Rgba};
use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_dispatch2, delegate_registry,
    dispatch2::Dispatch2,
    output::{OutputHandler, OutputState},
    reexports::calloop_wayland_source::WaylandSource,
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{
        Capability, SeatHandler, SeatState,
        keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers, RawModifiers},
        pointer::{PointerEvent, PointerEventKind, PointerHandler},
    },
    shell::{
        WaylandSurface,
        xdg::{
            XdgShell,
            window::{Window, WindowConfigure, WindowDecorations, WindowHandler},
        },
    },
    shm::{
        Shm, ShmHandler,
        slot::{Buffer, SlotPool},
    },
    subcompositor::SubcompositorState,
};
use wayland_client::{
    Connection, Proxy, QueueHandle,
    globals::registry_queue_init,
    protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_subsurface::WlSubsurface, wl_surface::WlSurface},
};
use wayland_protocols::wp::{
    presentation_time::client::{
        wp_presentation::WpPresentation,
        wp_presentation_feedback::{self, WpPresentationFeedback},
    },
    content_type::v1::client::{wp_content_type_manager_v1::WpContentTypeManagerV1, wp_content_type_v1},
    viewporter::client::{wp_viewport::WpViewport, wp_viewporter::WpViewporter},
};

use crate::screen;
use camera::{Camera, PREVIEW, Size};
use measure::{AFTER, Frame, GRID, Lit, Region, Results, SLOT, SLOTS, Simulation};

const APPS: [&str; 2] = ["luneo-lag-monitor", "luneo-lag-tv"];
/// Both screens are lit this long, us.
const FLASH: i64 = 250_000;
/// After a flash until its frames have arrived, us.
const ARRIVED: i64 = 40_000;
/// So many changes in a row that weren't seen: look for the screens again.
const LOST: u32 = 6;
const MONITOR: usize = 0;
const TV: usize = 1;

fn now() -> i64 {
    let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid timespec. The camera's frames have this clock too.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut t) };
    t.tv_sec * 1_000_000 + t.tv_nsec / 1000
}

/// What the camera's thread shares.
#[derive(Default)]
struct Seen {
    frames: Mutex<VecDeque<Frame>>,
    preview: Mutex<Option<Vec<u8>>>,
    error: Mutex<Option<String>>,
    /// When which patches were lit, for the simulation.
    lit: Mutex<Vec<(i64, [bool; 2])>>,
}

impl Seen {
    fn push(&self, f: Frame) {
        let mut l = self.frames.lock().unwrap();
        while l.front().is_some_and(|o| o.at < f.at - 4_000_000) {
            l.pop_front();
        }
        l.push_back(f);
    }

    fn between(&self, from: i64, to: i64) -> Vec<Frame> {
        self.frames.lock().unwrap().iter().filter(|f| f.at >= from && f.at < to).cloned().collect()
    }
}

/// Where the frames come from.
#[derive(Clone)]
enum Eye {
    Camera(PathBuf, Vec<Size>),
    Simulation([i64; 2]),
}

/// Stops its thread when dropped; the next one waits until the camera is free.
struct Watch {
    seen: Arc<Seen>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Watch {
    fn start(eye: &Eye, size: usize) -> Watch {
        let (seen, stop) = (Arc::new(Seen::default()), Arc::new(AtomicBool::new(false)));
        let (s, quit, eye) = (seen.clone(), stop.clone(), eye.clone());
        let thread = std::thread::spawn(move || {
            let done = match eye {
                Eye::Camera(path, sizes) => watch(&path, sizes[size % sizes.len()], &s, &quit),
                Eye::Simulation(latency) => {
                    simulate(latency, &s, &quit);
                    Ok(())
                }
            };
            if let Err(e) = done {
                *s.error.lock().unwrap() = Some(e);
            }
        });
        Watch { seen, stop, thread: Some(thread) }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn watch(path: &std::path::Path, size: Size, seen: &Seen, stop: &AtomicBool) -> Result<(), String> {
    let mut camera = Camera::start(path, size)?;
    let mut shown = 0;
    let mut grey = Vec::new();
    while !stop.load(Ordering::Relaxed) {
        let due = now() - shown > 100_000;
        let f = camera.next(due.then_some(&mut grey))?;
        if due {
            shown = now();
            *seen.preview.lock().unwrap() = Some(std::mem::take(&mut grey));
        }
        seen.push(f);
    }
    Ok(())
}

fn simulate(latency: [i64; 2], seen: &Seen, stop: &AtomicBool) {
    let mut sim = Simulation { latency, period: 8333, noise: 1 };
    let mut at = now();
    while !stop.load(Ordering::Relaxed) {
        at += sim.period;
        std::thread::sleep(Duration::from_micros((at - now()).max(0) as u64));
        let lit = seen.lit.lock().unwrap().clone();
        let f = sim.frame(at, |s, t| lit.iter().rev().find(|l| l.0 <= t).is_some_and(|l| l.1[s]));
        let big = (0..PREVIEW.0 * PREVIEW.1).map(|i| f.cells[i / PREVIEW.0 / 4 * GRID.0 + i % PREVIEW.0 / 4] as u8).collect();
        *seen.preview.lock().unwrap() = Some(big);
        seen.push(f);
    }
}

/// A surface on top of a window, scaled to its place.
struct Part {
    surface: WlSurface,
    sub: WlSubsurface,
    viewport: WpViewport,
}

struct Pane {
    window: Window,
    viewport: WpViewport,
    patch: Part,
    /// Pixels per logical one.
    scale: f32,
    size: (u32, u32),
    /// Kept as long as it is shown.
    shown: Option<Buffer>,
}

enum Phase {
    Aim { start: i64, slot: i64 },
    /// Dark; the next change comes when the timer fires.
    Dark,
    Lit { at: i64 },
    /// Dark again, the frames of the change are arriving.
    Arriving { at: i64 },
}

struct Lag {
    registry: RegistryState,
    outputs: OutputState,
    seats: SeatState,
    shm: Shm,
    pool: SlotPool,
    qh: QueueHandle<Lag>,
    conn: Connection,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    renderer: Renderer,
    theme: Theme,
    panes: Vec<Pane>,
    preview: Option<Part>,
    preview_shown: Option<Buffer>,
    /// One pixel each.
    black: Buffer,
    white: Buffer,
    /// The monitor's lit patch, less and less bright, and which it is: a dazzled camera can't tell the brightness.
    greys: Vec<Buffer>,
    grey: usize,
    eye: Eye,
    size: usize,
    watch: Watch,
    phase: Phase,
    regions: Option<[Region; 2]>,
    /// Which screens the last round of aiming found.
    found: [bool; 2],
    missed: u32,
    trouble: Option<&'static str>,
    results: Results,
    random: u32,
    exit: bool,
    error: Option<String>,
    /// `--record`: the reduced camera frames of every round of aiming and every change, one JSON line each.
    record: Option<std::io::BufWriter<std::fs::File>>,
    presentation: Option<WpPresentation>,
    /// From each change until the compositor put it out, ms (its own clock is CLOCK_MONOTONIC), and changes it never showed.
    out: [Vec<f64>; 2],
    dropped: [u32; 2],
}

impl Lag {
    fn write(&mut self, kind: &str, at: i64, frames: &[Frame], said: String) {
        use std::io::Write;
        eprintln!("luneo-games: {kind}: {said}");
        let Some(out) = &mut self.record else { return };
        let frames: Vec<_> = frames.iter().map(|f| (f.at - at, f.cells.iter().map(|c| (c * 10.0).round() as u16).collect::<Vec<_>>())).collect();
        let line = serde_json::json!({ "kind": kind, "said": said, "grid": [GRID.0, GRID.1], "tenths": frames });
        if let Err(e) = writeln!(out, "{line}").and_then(|_| out.flush()) {
            eprintln!("luneo-games: --record: {e}");
            self.record = None;
        }
    }

    fn ready(&self) -> bool {
        self.panes.iter().all(|p| p.size.0 > 0)
    }

    /// Lights the patches, both with one flush. Returns when.
    fn light(&mut self, lit: [bool; 2]) -> i64 {
        for (i, (pane, on)) in self.panes.iter().zip(lit).enumerate() {
            let bright = if i == MONITOR { &self.greys[self.grey] } else { &self.white };
            let s = &pane.patch.surface;
            // Not `attach_to`: it refuses a buffer that is shown already, but these never change.
            s.attach(Some(if on { bright } else { &self.black }.wl_buffer()), 0, 0);
            s.damage_buffer(0, 0, 1, 1);
        }
        let at = now();
        for (i, pane) in self.panes.iter().enumerate() {
            if let Some(p) = &self.presentation {
                p.feedback(&pane.patch.surface, &self.qh, Sent(i, at));
            }
            pane.patch.surface.commit();
        }
        let _ = self.conn.flush();
        let mut l = self.watch.seen.lit.lock().unwrap();
        if l.len() > 64 {
            l.drain(..32);
        }
        l.push((at, lit));
        at
    }

    fn aim(&mut self) {
        self.regions = None;
        self.missed = 0;
        self.phase = Phase::Aim { start: 0, slot: 0 };
    }

    fn next_size(&mut self) {
        self.size += 1;
        self.grey = 0;
        // The old one lets go of the camera first.
        self.watch.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.watch.thread.take() {
            let _ = t.join();
        }
        self.watch = Watch::start(&self.eye, self.size);
        self.results = Results::default();
        self.aim();
    }

    /// The next step of the measurement; returns how long until the one after it.
    fn step(&mut self) -> Duration {
        if !self.ready() {
            return Duration::from_millis(20);
        }
        let error = self.watch.seen.error.lock().unwrap().take();
        if let Some(e) = error {
            let sizes = if let Eye::Camera(_, s) = &self.eye { s.len() } else { 0 };
            // Not every size a camera offers fits through its cable.
            if self.watch.seen.frames.lock().unwrap().is_empty() && self.size + 1 < sizes {
                eprintln!("luneo-games: {e} Trying a smaller size.");
                self.next_size();
            } else {
                self.error = Some(e);
                self.exit = true;
            }
        }
        let until = |t: i64| Duration::from_micros((t - now()).max(0) as u64);
        match self.phase {
            Phase::Aim { mut start, slot } => {
                let round = 2 * SLOTS.len() as i64;
                if slot == round {
                    let seen = self.watch.seen.between(start, start + round * SLOT);
                    let [monitor, tv] = measure::find(&seen, start);
                    if self.grey + 1 < self.greys.len() && monitor.as_ref().is_some_and(|m| measure::too_bright(&seen, m)) {
                        self.grey += 1;
                        self.phase = Phase::Aim { start: 0, slot: 0 };
                        return Duration::from_millis(100);
                    }
                    self.found = [monitor.is_some(), tv.is_some()];
                    let told = |r: &Option<Region>| r.as_ref().map_or("not found".into(), |r| format!("{:?} in {} cells, stray {:.2}", r.bounds(), r.cells.len(), r.stray));
                    let said = format!("{} frames, monitor {}, TV set {}", seen.len(), told(&monitor), told(&tv));
                    self.write("aim", start, &seen, said);
                    if let (Some(monitor), Some(tv)) = (monitor, tv) {
                        self.regions = Some([monitor, tv]);
                        self.results = Results::default();
                        self.trouble = None;
                        self.phase = Phase::Dark;
                    } else {
                        self.phase = Phase::Aim { start: 0, slot: 0 };
                    }
                    self.light([false; 2]);
                    self.show_preview();
                    self.paint();
                    return Duration::from_millis(400);
                }
                let lit = SLOTS[slot as usize % SLOTS.len()];
                let at = self.light([lit == Lit::Monitor, lit == Lit::Tv]);
                if slot == 0 {
                    start = at;
                }
                self.phase = Phase::Aim { start, slot: slot + 1 };
                self.show_preview();
                until(start + (slot + 1) * SLOT)
            }
            Phase::Dark => {
                let at = self.light([true; 2]);
                self.phase = Phase::Lit { at };
                until(at + FLASH)
            }
            Phase::Lit { at } => {
                self.light([false; 2]);
                self.phase = Phase::Arriving { at };
                until(at + FLASH.max(AFTER) + ARRIVED)
            }
            Phase::Arriving { at } => {
                self.phase = Phase::Dark;
                self.evaluate(at);
                self.show_preview();
                self.paint();
                // At random, or the changes would keep step with a screen's rate.
                self.random = self.random.wrapping_mul(1664525).wrapping_add(1013904223);
                Duration::from_micros(300_000 + (self.random >> 8) as u64 % 250_000)
            }
        }
    }

    fn evaluate(&mut self, at: i64) {
        let Some([monitor, tv]) = &self.regions else { return };
        let frames = self.watch.seen.between(at - measure::BEFORE, at + AFTER);
        let rise = measure::rise(&frames, [monitor, tv], at);
        let said = match &rise {
            Ok(r) => format!("monitor {:.1} ms, TV set {:.1} ms", r[0] / 1000.0, r[1] / 1000.0),
            Err(e) => e.to_string(),
        };
        self.write("change", at, &frames, said);
        match rise {
            Ok(r) => {
                self.missed = 0;
                self.trouble = None;
                self.results.list.push(r.map(|v| v / 1000.0));
            }
            Err(e) => {
                self.missed += 1;
                self.trouble = Some(e);
                if self.missed >= LOST {
                    self.aim();
                }
            }
        }
    }

    /// The camera's picture with what was found in it, on the monitor.
    fn show_preview(&mut self) {
        let Some(grey) = self.watch.seen.preview.lock().unwrap().take() else { return };
        let Some(part) = &self.preview else { return };
        let (w, h) = PREVIEW;
        let Ok((buffer, px)) = self.pool.create_buffer(w as i32, h as i32, w as i32 * 4, wl_shm::Format::Xrgb8888) else { return };
        for (p, g) in px.as_chunks_mut::<4>().0.iter_mut().zip(&grey) {
            *p = [*g, *g, *g, 255];
        }
        for (r, c) in self.regions.iter().flatten().zip([self.theme.accent, Rgba(90, 220, 120, 255)]) {
            let [l, t, r, b] = r.bounds().map(|v| v * 4);
            for y in t..b {
                for x in l..r {
                    if x < l + 2 || x + 2 >= r || y < t + 2 || y + 2 >= b {
                        px[(y * w + x) * 4..][..4].copy_from_slice(&[c.2, c.1, c.0, 255]);
                    }
                }
            }
        }
        if buffer.attach_to(&part.surface).is_ok() {
            part.surface.damage_buffer(0, 0, w as i32, h as i32);
            part.surface.commit();
            self.preview_shown = Some(buffer);
        }
    }

    /// The words and numbers around the patches.
    fn paint(&mut self) {
        for which in [MONITOR, TV] {
            let (scale, (w, h)) = (self.panes[which].scale, self.panes[which].size);
            let (pw, ph) = ((w as f32 * scale).round() as u32, (h as f32 * scale).round() as u32);
            let text = Text::of(self, which);
            let mut c = self.renderer.canvas(scale);
            text.draw(&mut c, &self.theme, w as f32, h as f32, which == TV);
            let px = match self.renderer.snapshot(pw, ph) {
                Ok(px) => px,
                Err(e) => {
                    eprintln!("luneo-games: {e}");
                    return;
                }
            };
            let Ok((buffer, to)) = self.pool.create_buffer(pw as i32, ph as i32, pw as i32 * 4, wl_shm::Format::Xrgb8888) else { return };
            for (t, p) in to.as_chunks_mut::<4>().0.iter_mut().zip(px.as_chunks::<4>().0) {
                *t = [p[2], p[1], p[0], 255];
            }
            let pane = &mut self.panes[which];
            let surface = pane.window.wl_surface();
            if buffer.attach_to(surface).is_ok() {
                pane.viewport.set_destination(w as i32, h as i32);
                surface.damage_buffer(0, 0, pw as i32, ph as i32);
                surface.commit();
                pane.shown = Some(buffer);
            }
        }
    }

    /// Places the patch (and the camera's picture) after a new size.
    fn arrange(&mut self, which: usize) {
        let pane = &self.panes[which];
        let (w, h) = (pane.size.0 as i32, pane.size.1 as i32);
        // In the middle: a screen is lit from above to below, so the place counts. Low, so that it is lit in one go.
        let (pw, ph) = (w * 2 / 5, h / 4);
        pane.patch.viewport.set_destination(pw, ph);
        pane.patch.sub.set_position((w - pw) / 2, (h - ph) / 2);
        if which == MONITOR
            && let Some(p) = &self.preview
        {
            let ph = h * 3 / 10;
            let pw = ph * 4 / 3;
            p.viewport.set_destination(pw, ph);
            p.sub.set_position(w - pw - w / 40, w / 40);
        }
    }
}

/// What a screen says.
struct Text {
    title: &'static str,
    notes: Vec<String>,
    number: String,
    under: Vec<String>,
}

impl Text {
    fn of(lag: &Lag, which: usize) -> Text {
        let mut t = Text { title: ["Monitor", "TV set"][which], notes: Vec::new(), number: String::new(), under: Vec::new() };
        let summary = lag.results.summary();
        if lag.regions.is_none() {
            t.notes.push("Point the camera so that it sees both screens.".into());
            t.notes.push(match lag.found {
                [false, false] => "Neither patch found yet.".into(),
                [true, false] => "The monitor's patch is found, the TV set's isn't.".into(),
                [false, true] => "The TV set's patch is found, the monitor's isn't.".into(),
                [true, true] => "Looking for both patches again.".into(),
            });
        } else if let Some(e) = lag.trouble {
            t.notes.push(format!("Last change not counted: {e}."));
        } else if lag.regions.iter().flatten().any(|r| r.stray > 0.15) {
            t.notes.push("One screen's light falls on the other: turn them, or darken the room.".into());
        } else {
            t.notes.push("Measuring. Don't move the camera.".into());
        }
        if which == MONITOR {
            if let Eye::Camera(_, sizes) = &lag.eye {
                let s = sizes[lag.size % sizes.len()];
                t.notes.push(format!("Camera: {}×{}, {} pictures per second", s.width, s.height, s.rate));
            } else {
                t.notes.push("Simulated camera".into());
            }
            t.notes.push("C: another camera size   R: start again   Esc: quit".into());
        }
        if let Some(s) = summary {
            // One change alone says little.
            if s.count < 5 {
                t.number = format!("{} …", s.count);
            } else {
                t.number = format!("{:.1} ms {}", s.lag.abs(), if s.lag < 0.0 { "earlier" } else { "later" });
                if which == MONITOR {
                    t.number.insert_str(0, "TV set ");
                }
                t.under.push(format!("± {:.1} ms from {} changes, single ones {:.0} to {:.0}", s.within, s.count, s.least, s.most));
                t.under.push(format!("Until the light, about: monitor {:.0} ms, TV set {:.0} ms", s.total[0], s.total[1]));
            }
        }
        t
    }

    fn draw(&self, c: &mut Canvas, theme: &Theme, w: f32, h: f32, centred: bool) {
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
        // Relative to the height, and never wider than the screen.
        let k = (h / 480.0).min(w / 640.0);
        let mut line = |s: &str, y: f32, size: f32, strong: bool, middle: bool, colour: Rgba| {
            let mut f = ui(theme, size * k, strong);
            let wide = c.measure(s, f);
            let room = if middle { w * 0.92 } else { w * 0.6 };
            if wide > room {
                f = ui(theme, size * k * room / wide, strong);
            }
            let x = if middle { (w - c.measure(s, f)) / 2.0 } else { w / 40.0 };
            c.text(x, y, s, f, colour);
        };
        let (ink, soft) = (Rgba(235, 230, 220, 255), Rgba(170, 165, 155, 255));
        line(self.title, h * 0.08, 26.0, true, centred, ink);
        for (i, s) in self.notes.iter().enumerate() {
            line(s, h * (0.155 + 0.05 * i as f32), 16.0, false, centred, soft);
        }
        line(&self.number, h * 0.74, 56.0, true, true, theme.accent);
        for (i, s) in self.under.iter().enumerate() {
            line(s, h * (0.85 + 0.055 * i as f32), 17.0, false, true, soft);
        }
    }
}

struct Nothing;

/// A change on one screen, sent at this time: the compositor says when it went out to the screen.
struct Sent(usize, i64);

impl Dispatch2<WpPresentationFeedback, Lag> for Sent {
    fn event(&self, lag: &mut Lag, _: &WpPresentationFeedback, e: wp_presentation_feedback::Event, _: &Connection, _: &QueueHandle<Lag>) {
        match e {
            wp_presentation_feedback::Event::Presented { tv_sec_hi, tv_sec_lo, tv_nsec, .. } => {
                let at = (((tv_sec_hi as i64) << 32) | tv_sec_lo as i64) * 1_000_000 + tv_nsec as i64 / 1000;
                lag.out[self.0].push((at - self.1) as f64 / 1000.0);
            }
            wp_presentation_feedback::Event::Discarded => lag.dropped[self.0] += 1,
            _ => {}
        }
    }
}

macro_rules! ignore_events {
    ($($t:ty),* $(,)?) => {$(
        impl Dispatch2<$t, Lag> for Nothing {
            fn event(&self, _: &mut Lag, _: &$t, _: <$t as Proxy>::Event, _: &Connection, _: &QueueHandle<Lag>) {}
        }
    )*};
}

ignore_events!(WpPresentation, WpViewporter, WpViewport, WpContentTypeManagerV1, wp_content_type_v1::WpContentTypeV1);

impl WindowHandler for Lag {
    fn request_close(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &Window) {
        self.exit = true;
    }

    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, window: &Window, cfg: WindowConfigure, _: u32) {
        let Some(i) = self.panes.iter().position(|p| &p.window == window) else { return };
        let size = match cfg.new_size {
            (Some(w), Some(h)) => (w.get(), h.get()),
            _ => (960, 640),
        };
        if self.panes[i].size == size {
            return;
        }
        self.panes[i].size = size;
        self.arrange(i);
        if self.ready() {
            self.light([false; 2]);
            self.aim();
            self.paint();
        }
    }
}

impl KeyboardHandler for Lag {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        match e.keysym {
            Keysym::Escape | Keysym::q => self.exit = true,
            Keysym::r => {
                self.results = Results::default();
                self.grey = 0;
                self.aim();
            }
            Keysym::c => {
                self.next_size();
            }
            _ => {}
        }
    }
    fn repeat_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: RawModifiers, _: u32) {}
}

impl PointerHandler for Lag {
    fn pointer_frame(&mut self, _: &Connection, _: &QueueHandle<Self>, p: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            if let PointerEventKind::Enter { serial } = e.kind {
                p.set_cursor(serial, None, 0, 0);
            }
        }
    }
}

impl CompositorHandler for Lag {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &WlSurface, _: &wl_output::WlOutput) {}
}

impl OutputHandler for Lag {
    fn output_state(&mut self) -> &mut OutputState {
        &mut self.outputs
    }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}

impl SeatHandler for Lag {
    fn seat_state(&mut self) -> &mut SeatState {
        &mut self.seats
    }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, _: Capability) {}
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}

impl ShmHandler for Lag {
    fn shm_state(&mut self) -> &mut Shm {
        &mut self.shm
    }
}

impl ProvidesRegistryState for Lag {
    fn registry(&mut self) -> &mut RegistryState {
        &mut self.registry
    }
    registry_handlers![OutputState, SeatState];
}

delegate_registry!(Lag);
delegate_dispatch2!(Lag);

/// The monitor to compare with: not the TV set, rather a big one than the laptop's.
fn monitor(names: &[String]) -> Option<&String> {
    let others = || names.iter().filter(|n| !n.starts_with("NET-"));
    others().find(|n| !n.starts_with("eDP-") && !n.starts_with("LVDS-")).or_else(|| others().next())
}

/// `lag [--screen NAME] [--monitor OUTPUT] [--camera FILE] [--simulate MS,MS] [--record FILE] [--seconds N]`
pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut tv, mut other, mut path, mut simulated) = (None, None, None, None);
    let (mut record, mut seconds) = (None, None);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screen" => tv = args.next(),
            "--monitor" => other = args.next(),
            "--camera" => path = args.next().map(PathBuf::from),
            "--simulate" => {
                let v = args.next().unwrap_or_default();
                let ms = |s: &str| s.parse::<f64>().ok().filter(|v| (0.0..100.0).contains(v)).map(|v| (v * 1000.0) as i64);
                simulated = Some(v.split_once(',').and_then(|(a, b)| Some([ms(a)?, ms(b)?])).ok_or("--simulate needs two latencies in ms, e.g. 15,32")?);
            }
            "--record" => {
                let file = args.next().ok_or("--record needs a file")?;
                record = Some(std::io::BufWriter::new(std::fs::File::create(&file).map_err(|e| format!("{file}: {e}"))?));
            }
            "--seconds" => seconds = Some(args.next().and_then(|v| v.parse::<u64>().ok()).ok_or("--seconds needs a number")?),
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    let names: Vec<String> = screen::outputs().into_iter().map(|o| o.0).collect();
    let tv = tv.map(|n| format!("NET-{n}")).or_else(|| names.iter().find(|n| n.starts_with("NET-")).cloned());
    let tv = tv.filter(|n| names.contains(n)).ok_or("The TV set isn't on.")?;
    let other = other.or_else(|| monitor(&names).cloned()).filter(|n| names.contains(n) && *n != tv).ok_or("There is no monitor to compare with.")?;
    if crate::library::running().is_some_and(|n| !n.monitor) {
        return Err("A game is running on the TV set. Quit it first.".into());
    }
    let eye = match simulated {
        Some(l) => Eye::Simulation(l),
        None => camera::choose(path).map(|(p, s)| Eye::Camera(p, s))?,
    };
    let s = |e: &dyn std::fmt::Display| e.to_string();
    let conn = Connection::connect_to_env().map_err(|e| format!("no Wayland display: {e}"))?;
    let (globals, mut queue) = registry_queue_init::<Lag>(&conn).map_err(|e| s(&e))?;
    let qh = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh).map_err(|e| s(&e))?;
    let subs = SubcompositorState::bind(compositor.wl_compositor().clone(), &globals, &qh).map_err(|e| s(&e))?;
    let xdg = XdgShell::bind(&globals, &qh).map_err(|e| s(&e))?;
    let viewporter: WpViewporter = globals.bind(&qh, 1..=1, Nothing).map_err(|e| s(&e))?;
    let types: Option<WpContentTypeManagerV1> = globals.bind(&qh, 1..=1, Nothing).ok();
    let shm = Shm::bind(&globals, &qh).map_err(|e| s(&e))?;
    let mut pool = SlotPool::new(1 << 20, &shm).map_err(|e| s(&e))?;
    let mut pixel = |v: u8| -> Result<Buffer, String> {
        let (b, px) = pool.create_buffer(1, 1, 4, wl_shm::Format::Xrgb8888).map_err(|e| e.to_string())?;
        px.fill(v);
        Ok(b)
    };
    let (black, white) = (pixel(0)?, pixel(255)?);
    let greys = [255, 180, 125, 90, 60].into_iter().map(&mut pixel).collect::<Result<Vec<_>, _>>()?;
    let mut lag = Lag {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        shm,
        pool,
        qh: qh.clone(),
        conn: conn.clone(),
        keyboard: None,
        pointer: None,
        renderer: Renderer::new(None, &[], FONT_FILES)?,
        theme: luneo_kit::desk::theme().unwrap_or_default().theme(),
        panes: Vec::new(),
        preview: None,
        preview_shown: None,
        black,
        white,
        greys,
        grey: 0,
        watch: Watch::start(&eye, 0),
        eye,
        size: 0,
        phase: Phase::Aim { start: 0, slot: 0 },
        regions: None,
        found: [false; 2],
        missed: 0,
        trouble: None,
        results: Results::default(),
        random: now() as u32,
        exit: false,
        error: None,
        record,
        presentation: globals.bind(&qh, 1..=1, Nothing).ok(),
        out: Default::default(),
        dropped: [0; 2],
    };
    queue.roundtrip(&mut lag).map_err(|e| s(&e))?;
    queue.roundtrip(&mut lag).map_err(|e| s(&e))?;
    for (name, app) in [&other, &tv].into_iter().zip(APPS) {
        let find = |o: &wl_output::WlOutput| lag.outputs.info(o).filter(|i| i.name.as_ref() == Some(name));
        let (output, info) = lag.outputs.outputs().find_map(|o| find(&o).map(|i| (o, i))).ok_or_else(|| format!("no screen {name}"))?;
        let pixels = info.modes.iter().find(|m| m.current).map(|m| m.dimensions);
        let scale = match (pixels, info.logical_size) {
            (Some(p), Some(l)) if l.0 > 0 && l.1 > 0 => (p.0.max(p.1) as f32 / l.0.max(l.1) as f32).clamp(0.5, 3.0),
            _ => 1.0,
        };
        let part = |lag: &Lag, parent: &WlSurface| {
            let (sub, surface) = subs.create_subsurface(parent.clone(), &lag.qh);
            sub.set_desync();
            let viewport = viewporter.get_viewport(&surface, &lag.qh, Nothing);
            Part { surface, sub, viewport }
        };
        let window = xdg.create_window(compositor.create_surface(&qh), WindowDecorations::RequestServer, &qh);
        window.set_app_id(app);
        window.set_title(format!("Lag test: {name}"));
        // As a game: real full screen, no flicker filter, VRR.
        if let Some(t) = &types {
            t.get_surface_content_type(window.wl_surface(), &qh, Nothing).set_content_type(wp_content_type_v1::Type::Game);
        }
        window.set_fullscreen(Some(&output));
        let patch = part(&lag, window.wl_surface());
        if name == &other {
            lag.preview = Some(part(&lag, window.wl_surface()));
        }
        let viewport = viewporter.get_viewport(window.wl_surface(), &qh, Nothing);
        window.commit();
        lag.panes.push(Pane { window, viewport, patch, scale, size: (0, 0), shown: None });
    }
    // luneo-wm opens both on the active screen, whatever they ask for.
    screen::to_output(APPS[MONITOR], other.clone(), true);
    screen::to_output(APPS[TV], tv.clone(), true);
    let mut events: EventLoop<Lag> = EventLoop::try_new().map_err(|e| s(&e))?;
    WaylandSource::new(conn, queue).insert(events.handle()).map_err(|e| s(&e))?;
    let timer = Timer::from_duration(Duration::from_millis(300));
    events.handle().insert_source(timer, |_, _, lag: &mut Lag| TimeoutAction::ToDuration(lag.step())).map_err(|e| s(&e))?;
    let end = seconds.map(|s| now() + s as i64 * 1_000_000);
    while !lag.exit && end.is_none_or(|e| now() < e) {
        events.dispatch(Some(Duration::from_millis(500)), &mut lag).map_err(|e| s(&e))?;
    }
    for (name, (out, dropped)) in [&other, &tv].into_iter().zip(lag.out.iter().zip(lag.dropped)) {
        let mut v = out.clone();
        v.sort_unstable_by(f64::total_cmp);
        let Some(last) = v.len().checked_sub(1) else { continue };
        let part = |p: usize| v[last * p / 100];
        println!("{name}: {} changes went out after {:.1} ms (middle; {:.1} to {:.1}, 90 % within {:.1}), {dropped} never shown", v.len(), part(50), v[0], v[last], part(90));
        eprintln!("luneo-games: {name} in order: {}", out.iter().map(|v| format!("{v:.0}")).collect::<Vec<_>>().join(" "));
    }
    if let Some(r) = lag.results.summary().filter(|r| r.count >= 5) {
        println!("{tv} is {:.1} ms later than {other} (± {:.1}, {} changes, {:.0} to {:.0}); until the light about {:.0} and {:.0} ms", r.lag, r.within, r.count, r.least, r.most, r.total[1], r.total[0]);
    }
    lag.error.map_or(Ok(()), Err)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_with_the_big_monitor() {
        let pick = |l: &[&str]| monitor(&l.iter().map(|s| s.to_string()).collect::<Vec<_>>()).cloned();
        assert_eq!(pick(&["NET-tv", "eDP-1", "DP-2"]).as_deref(), Some("DP-2"));
        assert_eq!(pick(&["NET-tv", "eDP-1"]).as_deref(), Some("eDP-1"));
        assert_eq!(pick(&["NET-tv"]), None);
    }
}
