//! `luneo-games geometry`: a test picture on the TV set to put the desktop's picture right, as in a TV's own menu.
//! It shows the whole picture of the mode and draws what would be used of it. Saving writes `[beam.geometry.<mode>]`.

use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use luneo_beam_proto::Mode;
use luneo_kit::draw::ui;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Options};
use luneo_render::{Canvas, Rgba};
use luneo_wmconf::{BeamGeometry, MAX_BEND, MIN_AREA};

use crate::screen;

const APP: &str = "luneo-geometry";
const ROWS: [&str; 8] = ["Position left/right", "Position up/down", "Width", "Height", "Pincushion", "Trapezoid", "Slant", "Bow"];

#[derive(serde::Serialize, serde::Deserialize)]
struct Note {
    mode: String,
    before: Option<BeamGeometry>,
}

/// The TV set shows the whole picture of its mode as long as this lives.
struct Whole {
    conf: PathBuf,
    note: PathBuf,
    name: String,
    mode: String,
    after: Option<BeamGeometry>,
}

impl Drop for Whole {
    fn drop(&mut self) {
        match screen::set_geometry(&self.conf, &self.name, &self.mode, self.after.as_ref()) {
            Ok(()) => drop(std::fs::remove_file(&self.note)),
            Err(e) => eprintln!("luneo-games: {e}"),
        }
    }
}

struct Adjust {
    g: BeamGeometry,
    /// Pixels of the mode.
    size: (u16, u16),
    /// Width of a pixel by its height on the tube.
    aspect: f32,
    row: usize,
    save: bool,
    pads: Vec<Pad>,
    looked: Instant,
}

/// Where to begin: about what a TV set shows.
fn first(w: u16, h: u16) -> BeamGeometry {
    let (x, y) = (w / 25, h / 25);
    BeamGeometry { area: [x, y, w - 2 * x, h - 2 * y], ..Default::default() }
}

fn change(g: &mut BeamGeometry, (w, h): (u16, u16), row: usize, by: i32) {
    let step = |at: u16, len: u16, all: u16| (at as i32 + by).clamp(0, (all - len) as i32) as u16;
    // Grows and shrinks on both sides, at an edge on the other one alone.
    let grow = |at: u16, len: u16, all: u16, least: u16| {
        let new = (len as i32 + 2 * by).clamp(least as i32, all as i32);
        let at = (at as i32 - (new - len as i32) / 2).clamp(0, all as i32 - new);
        (at as u16, new as u16)
    };
    let bend = |v: &mut f32| *v = (*v + by as f32 * 0.5).clamp(-MAX_BEND, MAX_BEND);
    let [x, y, aw, ah] = &mut g.area;
    match row {
        0 => *x = step(*x, *aw, w),
        1 => *y = step(*y, *ah, h),
        2 => (*x, *aw) = grow(*x, *aw, w, MIN_AREA[0]),
        3 => (*y, *ah) = grow(*y, *ah, h, MIN_AREA[1]),
        4 => bend(&mut g.pincushion),
        5 => bend(&mut g.trapezoid),
        6 => bend(&mut g.slant),
        _ => bend(&mut g.bow),
    }
}

impl Adjust {
    fn act(&mut self, cx: &mut Cx<Self>, a: Act, fast: bool) {
        match a {
            Act::Row(d) => self.row = (self.row as i32 + d).rem_euclid(ROWS.len() as i32) as usize,
            Act::By(d) => change(&mut self.g, self.size, self.row, if fast { d * 8 } else { d }),
            Act::Reset => self.g = first(self.size.0, self.size.1),
            Act::Save | Act::Cancel => {
                self.save = a == Act::Save;
                cx.exit = true;
            }
        }
        cx.redraw();
    }

    fn value(&self, row: usize) -> String {
        let [x, y, w, h] = self.g.area;
        match row {
            0 => x.to_string(),
            1 => y.to_string(),
            2 => w.to_string(),
            3 => h.to_string(),
            4 => format!("{:+.1}", self.g.pincushion),
            5 => format!("{:+.1}", self.g.trapezoid),
            6 => format!("{:+.1}", self.g.slant),
            _ => format!("{:+.1}", self.g.bow),
        }
    }

    /// Controllers may come while it is open; asks all of them again and again.
    fn poll(&mut self, cx: &mut Cx<Self>) {
        if self.looked.elapsed() > Duration::from_secs(2) || self.pads.is_empty() {
            self.looked = Instant::now();
            self.pads.retain(|p| p.path.exists());
            for i in 0..8 {
                let path = PathBuf::from(format!("/dev/input/js{i}"));
                if !self.pads.iter().any(|p| p.path == path) {
                    self.pads.extend(Pad::open(path));
                }
            }
        }
        let acts: Vec<Act> = self.pads.iter_mut().flat_map(Pad::acts).collect();
        for a in acts {
            self.act(cx, a, false);
        }
        cx.after(Duration::from_millis(30), Self::poll);
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Act {
    Row(i32),
    By(i32),
    Reset,
    Save,
    Cancel,
}

/// A controller by the kernel's joystick interface: directions, A saves, B cancels, Y resets.
struct Pad {
    path: PathBuf,
    file: std::fs::File,
    axes: Vec<i16>,
    /// The direction held, since when, and when it was reported last.
    held: Option<(Act, Instant, Instant)>,
}

impl Pad {
    fn open(path: PathBuf) -> Option<Pad> {
        let file = std::fs::OpenOptions::new().read(true).custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC).open(&path).ok()?;
        Some(Pad { path, file, axes: Vec::new(), held: None })
    }

    fn acts(&mut self) -> Vec<Act> {
        let mut out = Vec::new();
        let mut e = [0u8; 8];
        while matches!(self.file.read(&mut e), Ok(8)) {
            let (value, kind, number) = (i16::from_le_bytes([e[4], e[5]]), e[6], e[7] as usize);
            match (kind & 0x7f, kind & 0x80 != 0) {
                (2, _) => {
                    if self.axes.len() <= number {
                        self.axes.resize(number + 1, 0);
                    }
                    self.axes[number] = value;
                }
                (1, false) if value == 1 => out.extend(match number {
                    0 => Some(Act::Save),
                    1 => Some(Act::Cancel),
                    3 => Some(Act::Reset),
                    _ => None,
                }),
                _ => {}
            }
        }
        // The left stick, and the cross: its axes are the last two.
        let n = self.axes.len();
        let pushed = |i: usize| self.axes.get(i).map_or(0, |v| if v.unsigned_abs() > 20_000 { v.signum() as i32 } else { 0 });
        let cross = |i: usize| if n >= 6 { pushed(n - i) } else { 0 };
        let (x, y) = (if cross(2) != 0 { cross(2) } else { pushed(0) }, if cross(1) != 0 { cross(1) } else { pushed(1) });
        let now = Instant::now();
        let want = if y != 0 { Some(Act::Row(y)) } else { (x != 0).then_some(Act::By(x)) };
        self.held = match (want, self.held) {
            (None, _) => None,
            (Some(a), Some((b, since, last))) if a == b => {
                let every = Duration::from_millis(if matches!(a, Act::Row(_)) { 200 } else { 50 });
                if now - since > Duration::from_millis(400) && now - last >= every {
                    out.push(a);
                    Some((a, since, now))
                } else {
                    Some((b, since, last))
                }
            }
            (Some(a), _) => {
                out.push(a);
                Some((a, now, now))
            }
        };
        out
    }
}

impl luneo_kit::App for Adjust {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 255));
        // Drawn in the pixels of the mode, whatever the screen's scale.
        let k = w / self.size.0 as f32;
        let [left, top, aw, ah] = self.g.area.map(|v| v as f32);
        let sides = self.g.sides(self.g.area[2] as usize, self.g.area[3] as usize);
        let at = |u: f32, v: f32| {
            let (l, r) = sides[((v * ah) as usize).min(sides.len() - 1)];
            ((left + l + (r - l) * u) * k, (top + ah * v) * k)
        };
        let mut line = |points: &[(f32, f32)], width: f32, color: Rgba| {
            for p in points.windows(2) {
                c.line(p[0].0, p[0].1, p[1].0, p[1].1, width * k, color);
            }
        };
        let grey = Rgba(120, 120, 120, 255);
        let along = |u: f32| (0..=32).map(|i| at(u, i as f32 / 32.0)).collect::<Vec<_>>();
        for i in 1..12 {
            line(&along(i as f32 / 12.0), 2.0, grey);
        }
        for i in 1..9 {
            let v = i as f32 / 9.0;
            line(&[at(0.0, v), at(1.0, v)], 2.0, grey);
        }
        let ry = 0.46;
        let rx = ry * ah / self.aspect / aw;
        let round: Vec<_> = (0..=96).map(|i| (i as f32 / 96.0 * std::f32::consts::TAU).sin_cos()).map(|(s, c)| at(0.5 + rx * c, 0.5 + ry * s)).collect();
        line(&round, 3.0, Rgba(230, 230, 230, 255));
        // Just inside the edge: this frame has to be seen all around.
        let (iu, iv) = (2.0 / aw, 2.0 / ah);
        for u in [iu, 1.0 - iu] {
            let side: Vec<_> = (0..=64).map(|i| at(u, iv + (1.0 - 2.0 * iv) * i as f32 / 64.0)).collect();
            line(&side, 4.0, t.accent);
        }
        for v in [iv, 1.0 - iv] {
            line(&[at(0.0, v), at(1.0, v)], 4.0, t.accent);
        }
        let (pw, rh) = (370.0 * k, 25.0 * k);
        let ph = rh * ROWS.len() as f32 + 76.0 * k;
        let (px, py) = ((left + aw / 2.0) * k - pw / 2.0, (top + ah / 2.0) * k - ph / 2.0);
        c.rrect(px, py, pw, ph, 12.0 * k, Rgba(16, 14, 10, 255));
        c.border(px, py, pw, ph, 12.0 * k, 2.0 * k, grey);
        let f = ui(&t, 18.0 * k, true);
        for (i, name) in ROWS.iter().enumerate() {
            let y = py + 14.0 * k + rh * (i as f32 + 0.5);
            let on = i == self.row;
            if on {
                c.rrect(px + 8.0 * k, y - rh / 2.0, pw - 16.0 * k, rh, 6.0 * k, t.accent);
            }
            let ink = if on { t.on_accent } else { Rgba(225, 220, 210, 255) };
            c.text(px + 20.0 * k, y, name, f, ink);
            let v = if on { format!("◂ {} ▸", self.value(i)) } else { self.value(i) };
            let vw = c.measure(&v, f);
            c.text(px + pw - 20.0 * k - vw, y, &v, f, ink);
        }
        let sf = ui(&t, 15.0 * k, false);
        for (i, s) in ["Make the coloured frame just visible all around.", "Enter / A: save   Esc / B: cancel   R / Y: reset"].iter().enumerate() {
            let sw = c.measure(s, sf);
            c.text(px + (pw - sw) / 2.0, py + ph - (38.0 - 20.0 * i as f32) * k, s, sf, Rgba(190, 185, 175, 255));
        }
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        let a = match e.keysym {
            Keysym::Up => Act::Row(-1),
            Keysym::Down | Keysym::Tab => Act::Row(1),
            Keysym::Left => Act::By(-1),
            Keysym::Right => Act::By(1),
            Keysym::r | Keysym::R => Act::Reset,
            Keysym::Return | Keysym::KP_Enter => Act::Save,
            Keysym::Escape => Act::Cancel,
            _ => return,
        };
        let fast = cx.mods.shift;
        self.act(cx, a, fast);
    }
}

/// luneo-wm has to know the setting: one replaced by an update but not started again would refuse the whole file.
fn fresh_wm() -> bool {
    let var = |k| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let (Some(dir), Some(display)) = (var("XDG_RUNTIME_DIR"), var("WAYLAND_DISPLAY")) else { return true };
    let Ok(s) = std::os::unix::net::UnixStream::connect(dir.join(display)) else { return true };
    let mut who = libc::ucred { pid: 0, uid: 0, gid: 0 };
    let mut len = size_of::<libc::ucred>() as libc::socklen_t;
    // SAFETY: a valid socket, and a buffer of the length given.
    let r = unsafe { libc::getsockopt(s.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&raw mut who).cast(), &mut len) };
    r != 0 || !std::fs::read_link(format!("/proc/{}/exe", who.pid)).is_ok_and(|p| p.to_string_lossy().ends_with(" (deleted)"))
}

/// `geometry [--screen NAME] [--snapshot FILE]`
pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (mut name, mut shot) = (None, None);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--screen" => name = args.next(),
            "--snapshot" => shot = args.next(),
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    let conf = luneo_wmconf::default_path();
    let text = std::fs::read_to_string(&conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    let (name, now) = screen::find(&text, name.as_deref())?;
    let mode = Mode::from_name(&now.mode).filter(|m| m.is_scart()).ok_or("Only for a TV set over SCART.")?;
    let size = (mode.width() as u16, mode.height() as u16);
    let before = screen::geometry(&text, &name, &now.mode);
    let g = before.filter(|g| g.area != [0; 4]).unwrap_or_else(|| BeamGeometry { area: first(size.0, size.1).area, ..before.unwrap_or_default() });
    // Pixels as in BT.601: 480 lines have narrower ones, 576 wider ones.
    let aspect = if size.1.is_multiple_of(240) { 10.0 / 11.0 } else { 12.0 / 11.0 } * 720.0 / size.0 as f32 * if size.1 < 400 { 0.5 } else { 1.0 };
    let make = move |cx: &mut Cx<Adjust>| {
        cx.after(Duration::from_millis(30), Adjust::poll);
        Ok(Adjust { g, size, aspect, row: 0, save: false, pads: Vec::new(), looked: Instant::now() })
    };
    let theme = luneo_kit::desk::theme().unwrap_or_default().theme();
    let o = Options { app_id: APP, title: "TV picture".into(), min_size: None, theme, scale120: 120, image_budget: 4 << 20 };
    if let Some(file) = shot {
        let (_, w, h, px) = luneo_kit::snapshot(o, (size.0 as u32, size.1 as u32), make, |_| true)?;
        return luneo_kit::draw::write_pam(&file, w, h, &px).map_err(|e| e.to_string());
    }
    if crate::library::running().is_some_and(|n| !n.monitor) {
        return Err("A game is running on the TV set. Quit it first.".into());
    }
    if !fresh_wm() {
        return Err("luneo was updated: run `luneo restart-wm` first.".into());
    }
    let output = format!("NET-{name}");
    if !screen::outputs().iter().any(|o| o.0 == output) {
        return Err("The TV set isn't on.".into());
    }
    let was = screen::window_on(&output);
    let mut after = whole(&conf, name, &now.mode, before, &format!("{}x{}@", size.0, size.1))?;
    screen::to_output(APP, output.clone());
    let done = luneo_kit::run(o, make)?;
    if done.save {
        after.after = Some(done.g);
    }
    drop(after);
    if let Some(w) = was {
        // The screen goes and comes back with its new size.
        std::thread::sleep(Duration::from_millis(500));
        screen::bring_back(w, &output);
    }
    Ok(())
}

fn whole(conf: &Path, name: String, mode: &str, before: Option<BeamGeometry>, size: &str) -> Result<Whole, String> {
    let note = crate::state_dir().join(format!("geometry-{name}"));
    // Left by one that crashed: what it had to put back.
    let known = std::fs::read(&note).ok().and_then(|b| serde_json::from_slice::<Note>(&b).ok()).filter(|n| n.mode == mode && before.is_none());
    let before = known.map_or(before, |n| n.before);
    crate::library::write(&note, &serde_json::to_string(&Note { mode: mode.into(), before }).map_err(|e| e.to_string())?)?;
    let w = Whole { conf: conf.into(), note, name, mode: mode.into(), after: before };
    screen::set_geometry(conf, &w.name, mode, None)?;
    let end = Instant::now() + Duration::from_secs(5);
    while !screen::shows(&format!("NET-{}", w.name), size) {
        if Instant::now() > end {
            return Err("The TV set doesn't show its whole picture.".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Ok(w)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changes_stay_in_the_picture() {
        let size = (720, 480);
        let mut g = first(720, 480);
        assert_eq!(g.area, [28, 19, 664, 442]);
        change(&mut g, size, 0, 8);
        change(&mut g, size, 2, -2);
        assert_eq!(g.area, [38, 19, 660, 442]);
        for _ in 0..200 {
            change(&mut g, size, 0, 8);
        }
        assert_eq!(g.area, [60, 19, 660, 442]);
        change(&mut g, size, 2, 5);
        assert_eq!(g.area, [50, 19, 670, 442]);
        for _ in 0..200 {
            change(&mut g, size, 2, 8);
            change(&mut g, size, 3, -8);
            change(&mut g, size, 4, -8);
        }
        assert_eq!((g.area[0], g.area[2], g.area[3], g.pincushion), (0, 720, 200, -MAX_BEND));
        assert!(g.check().is_ok() && g.area_in(720, 480)[2] == 720);
    }
}
