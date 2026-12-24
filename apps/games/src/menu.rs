//! The menu over a running game: `luneo-games menu`, a program of its own that covers the game's screen, has the
//! controllers for itself and says on stdout what was chosen. The launcher starts it and puts the game to sleep meanwhile.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use luneo_kit::draw::{fit, ui};
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Pointer};
use luneo_render::{Canvas, Rgba};

use crate::joypad::{Press, Reader};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Choice {
    Continue,
    Save,
    Load,
    RetroArch,
    Overlay,
    Games,
    Quit,
    Force,
}

const WORDS: &[(Choice, &str, &str)] = &[
    (Choice::Continue, "continue", "Continue"),
    (Choice::Save, "save", "Save state"),
    (Choice::Load, "load", "Load state"),
    (Choice::RetroArch, "retroarch", "RetroArch menu"),
    (Choice::Overlay, "overlay", "Steam overlay"),
    (Choice::Games, "games", "Games"),
    (Choice::Quit, "quit", "Quit"),
    (Choice::Force, "force", "Force quit"),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    Retro,
    Steam,
    /// Steam wasn't started by us: its overlay can't be opened from here.
    Bare,
    /// Asked to quit, but it doesn't.
    Stuck,
}

impl Kind {
    fn word(self) -> &'static str {
        match self {
            Kind::Retro => "retro",
            Kind::Steam => "steam",
            Kind::Bare => "bare",
            Kind::Stuck => "stuck",
        }
    }

    fn rows(self) -> Vec<(Choice, &'static str)> {
        let named = |c: Choice| (c, WORDS.iter().find(|w| w.0 == c).map_or("", |w| w.2));
        match self {
            Kind::Retro => {
                let mut l: Vec<_> = [Choice::Continue, Choice::Save, Choice::Load, Choice::RetroArch, Choice::Games].map(named).into();
                l.push((Choice::Quit, "Save and quit"));
                l
            }
            Kind::Steam => [Choice::Continue, Choice::Overlay, Choice::Games, Choice::Quit].map(named).into(),
            Kind::Bare => [Choice::Continue, Choice::Games, Choice::Quit].map(named).into(),
            Kind::Stuck => vec![(Choice::Continue, "Wait"), named(Choice::Force)],
        }
    }
}

/// Shows the menu and waits for the answer. `None`: it couldn't be shown, its screen is gone, or `over` says that nobody needs it any more.
pub fn ask(output: &str, title: &str, kind: Kind, mut over: impl FnMut() -> bool) -> Option<Choice> {
    let mut child = Command::new(crate::program("luneo-games")).args(["menu", output, kind.word(), title]).stdout(Stdio::piped()).spawn().ok()?;
    loop {
        if child.try_wait().ok()?.is_some() {
            let out = child.wait_with_output().ok()?;
            let word = String::from_utf8_lossy(&out.stdout).trim().to_string();
            return WORDS.iter().find(|w| w.1 == word).map(|w| w.0);
        }
        if over() {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

struct Menu {
    title: String,
    kind: Kind,
    /// Quitting needs a second word: what wasn't saved is lost.
    sure: bool,
    sel: usize,
    hits: Hits<usize>,
    pads: Option<Reader>,
    began: Instant,
    done: Option<Choice>,
}

impl Menu {
    fn rows(&self) -> Vec<(Choice, &'static str)> {
        if self.sure { vec![(Choice::Continue, "Back"), (Choice::Quit, "Quit")] } else { self.kind.rows() }
    }

    fn step(&mut self, cx: &mut Cx<Self>, by: usize) {
        let n = self.rows().len();
        self.sel = (self.sel + by) % n;
        cx.redraw();
    }

    fn take(&mut self, cx: &mut Cx<Self>, i: usize) {
        let Some((c, _)) = self.rows().get(i).copied() else { return };
        match c {
            Choice::Continue if self.sure => (self.sure, self.sel) = (false, 0),
            Choice::Quit if matches!(self.kind, Kind::Steam | Kind::Bare) && !self.sure => (self.sure, self.sel) = (true, 0),
            c => self.end(cx, c),
        }
        cx.redraw();
    }

    fn end(&mut self, cx: &mut Cx<Self>, c: Choice) {
        self.done = Some(c);
        cx.exit = true;
    }

    fn back(&mut self, cx: &mut Cx<Self>) {
        if self.sure { self.take(cx, 0) } else { self.end(cx, Choice::Continue) }
    }

    fn pressed(&mut self, cx: &mut Cx<Self>, p: Press) {
        match p {
            Press::Up => self.step(cx, self.rows().len() - 1),
            Press::Down => self.step(cx, 1),
            Press::A => self.take(cx, self.sel),
            Press::B => self.back(cx),
            // The press that opened it may still be on its way.
            Press::Guide if self.began.elapsed() > Duration::from_millis(400) => self.end(cx, Choice::Continue),
            _ => {}
        }
    }
}

impl luneo_kit::App for Menu {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 150));
        let rows = self.rows();
        let about = match self.kind {
            _ if self.sure => "Unsaved progress is lost.",
            Kind::Stuck => "The game doesn't quit.",
            _ => "",
        };
        // From a TV set's 240 lines to a large monitor. A TV set hides the edges.
        let lines = rows.len() as f32 + 1.4 + if about.is_empty() { 0.0 } else { 0.8 };
        let row = (h * 0.8 / (lines + 0.6)).min((h * 0.058).max(40.0));
        let (f, bf) = (ui(&t, (row * 0.36).max(11.0), false), ui(&t, (row * 0.42).max(12.0), true));
        let bw = (row * 8.4).min(w * 0.84);
        let bh = row * (lines + 0.4);
        let (x, y) = ((w - bw) / 2.0, (h - bh) / 2.0);
        c.rrect(x, y, bw, bh, row * 0.36, t.surface);
        c.border(x, y, bw, bh, row * 0.36, 1.0, t.line_strong);
        let pad = row * 0.45;
        let title = fit(c, &self.title, bf, bw - 2.0 * pad);
        c.text(x + pad, y + row * 0.75, &title, bf, t.text);
        let mut top = y + row * 1.4;
        if !about.is_empty() {
            c.text(x + pad, y + row * 1.45, about, f, t.muted);
            top += row * 0.8;
        }
        for (i, (_, name)) in rows.iter().enumerate() {
            let r = [x + pad * 0.4, top + row * i as f32, bw - pad * 0.8, row * 0.94];
            let on = i == self.sel;
            if on {
                c.rrect(r[0], r[1], r[2], r[3], row * 0.2, t.accent);
            }
            c.text(x + pad, r[1] + r[3] / 2.0, name, f, if on { t.on_accent } else { t.text });
            self.hits.push(r, i);
        }
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        match e.keysym {
            Keysym::Up => self.pressed(cx, Press::Up),
            Keysym::Down | Keysym::Tab => self.pressed(cx, Press::Down),
            Keysym::Return | Keysym::KP_Enter | Keysym::space => self.pressed(cx, Press::A),
            Keysym::Escape | Keysym::BackSpace => self.back(cx),
            _ => {}
        }
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        let Some(i) = self.hits.at(x, y).map(|h| h.1) else { return };
        match p {
            Pointer::Move if i != self.sel => {
                self.sel = i;
                cx.redraw();
            }
            Pointer::Release { button: 0x110 } => self.take(cx, i),
            _ => {}
        }
    }
}

/// `luneo-games menu OUTPUT retro|steam|bare|stuck TITLE`
pub fn run(mut args: impl Iterator<Item = String>) -> Result<(), String> {
    let (Some(output), Some(kind), Some(title)) = (args.next(), args.next(), args.next()) else { return Err(crate::USAGE.into()) };
    let kind = [Kind::Retro, Kind::Steam, Kind::Bare, Kind::Stuck].into_iter().find(|k| k.word() == kind).ok_or(crate::USAGE)?;
    // SAFETY: plain syscall. Without its launcher nobody would hear the answer, and the controllers stay taken.
    unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) };
    let theme = luneo_kit::desk::theme().unwrap_or_default().theme();
    let o = Options { app_id: "luneo-games-menu", title: "Menu".into(), min_size: None, theme, scale120: 120, image_budget: 1 << 20 };
    let m = luneo_kit::run_over(o, Some(&output), |cx| {
        let tx = cx.sender();
        let pads = Reader::alone(|_| Duration::from_millis(140), move |p| tx.send(Box::new(move |m: &mut Menu, cx: &mut Cx<Menu>| m.pressed(cx, p))).is_ok());
        Ok(Menu { title, kind, sure: false, sel: 0, hits: Hits::default(), pads, began: Instant::now(), done: None })
    })?;
    if m.pads.is_none() {
        eprintln!("luneo-games: no controller can be read");
    }
    if let Some(c) = m.done {
        println!("{}", WORDS.iter().find(|w| w.0 == c).map_or("continue", |w| w.1));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_choice_has_its_word() {
        for k in [Kind::Retro, Kind::Steam, Kind::Bare, Kind::Stuck] {
            let l = k.rows();
            assert_eq!(l[0].0, Choice::Continue);
            assert!(l.iter().all(|r| !r.1.is_empty() && WORDS.iter().any(|w| w.0 == r.0)));
        }
    }
}
