//! luneo-printers: the printers CUPS knows (added ones and driverless printers on the network), the default printer,
//! each printer's options (paper, two-sided, colour, quality), a test page and the print queue. Without CUPS one row
//! sets printing up (root helper, password). No service: `--do` answers one command (once.rs).
//!
//! `luneo-printers [--theme T] [--override K=V]… [--scale120 N] | --do COMMAND`

mod cups;
mod once;

use std::time::{Duration, Instant};

use luneo_kit::draw::{fit, icon, ui};
use luneo_kit::window::Shape;
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Hits, Options, Pointer, ThemeArgs, desk};
use luneo_render::Canvas;
use luneo_render::theme::Theme;
use serde_json::{Value, json};

use crate::cups::{Change, Cups, OPTION_KEYS, Opt, Printer};

const ROW_H: f32 = 62.0;
const HEAD_H: f32 = 74.0;
const FOOT_H: f32 = 78.0;
const PAD: f32 = 24.0;
const BTN_LEFT: u32 = 0x110;
const BTN_BACK: u32 = 0x113;
const I_BACK: &str = "\u{f004d}";
const I_REFRESH: &str = "\u{f0450}";
/// While something is in the queue it is read again this often.
const QUEUE_EVERY: Duration = Duration::from_secs(4);

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Setup,
    Printer(String),
    Default,
    /// Index into the read options.
    Opt(usize),
    Keep,
    Test,
    Job(String),
}

#[derive(Clone, Debug, PartialEq)]
enum Hit {
    Row(usize),
    Step(usize, i64),
    Back,
    Refresh,
}

struct Printers {
    cups: Cups,
    /// Read at least once.
    known: bool,
    reading: bool,
    read_at: Instant,
    /// The printer whose page is open, and the row to go back to.
    open: Option<(String, usize)>,
    sel: usize,
    top: usize,
    opts: Option<(String, Vec<Opt>)>,
    opts_reading: Option<String>,
    /// A change runs: what it does.
    busy: Option<String>,
    /// The last change's outcome: text, error.
    last: Option<(String, bool)>,
    hits: Hits<Hit>,
    hover: Option<Hit>,
}

type C = Cx<Printers>;

impl Printers {
    fn rows(&self) -> Vec<Row> {
        let Some((name, _)) = &self.open else {
            let setup = self.known && !(self.cups.installed && self.cups.running);
            return setup.then_some(Row::Setup).into_iter().chain(self.cups.printers.iter().map(|p| Row::Printer(p.name.clone()))).collect();
        };
        let mut v = vec![Row::Default];
        v.extend((0..self.options().len()).map(Row::Opt));
        v.extend([Row::Keep, Row::Test]);
        v.extend(self.cups.jobs.iter().filter(|j| j.printer == *name).map(|j| Row::Job(j.id.clone())));
        v
    }

    fn printer(&self) -> Option<&Printer> {
        self.open.as_ref().and_then(|(n, _)| self.cups.printer(n).ok())
    }

    /// The options of the open printer, as far as they were read.
    fn options(&self) -> &[Opt] {
        let name = self.open.as_ref().map(|o| &o.0);
        self.opts.as_ref().filter(|(n, _)| Some(n) == name).map_or(&[], |(_, o)| o)
    }

    fn read(&mut self, cx: &mut C) {
        if std::mem::replace(&mut self.reading, true) {
            return;
        }
        cx.spawn(cups::read, |a: &mut Printers, cx, c| {
            a.reading = false;
            a.known = true;
            a.read_at = Instant::now();
            a.cups = c;
            // Gone meanwhile (switched off, removed).
            if a.open.is_some() && a.printer().is_none() {
                a.back();
            }
            if !a.cups.jobs.is_empty() {
                cx.after(QUEUE_EVERY, |a: &mut Printers, cx| {
                    if a.read_at.elapsed() >= QUEUE_EVERY {
                        a.read(cx);
                    }
                });
            }
            cx.show();
        });
    }

    fn read_opts(&mut self, cx: &mut C) {
        let Some((n, _)) = self.open.clone() else { return };
        if self.opts_reading.as_ref() == Some(&n) {
            return;
        }
        self.opts_reading = Some(n.clone());
        let of = n.clone();
        cx.spawn(move || cups::options(&of), move |a: &mut Printers, cx, r| {
            if a.opts_reading.as_ref() == Some(&n) {
                a.opts_reading = None;
            }
            match r {
                Ok(o) => a.opts = Some((n, o)),
                Err(e) => a.last = Some((e, true)),
            }
            cx.redraw();
        });
    }

    fn go(&mut self, cx: &mut C, name: &str) {
        self.open = Some((name.into(), self.sel));
        (self.sel, self.top) = (0, 0);
        self.last = None;
        if self.options().is_empty() {
            self.read_opts(cx);
        }
    }

    fn back(&mut self) {
        if let Some((_, sel)) = self.open.take() {
            (self.sel, self.top) = (sel, 0);
            self.last = None;
        }
    }

    /// Runs `f` off the loop, one at a time; then everything is read again.
    fn work(&mut self, cx: &mut C, what: String, f: impl FnOnce() -> Result<String, String> + Send + 'static) {
        if self.busy.is_some() {
            return;
        }
        self.last = None;
        self.busy = Some(what);
        cx.spawn(f, |a: &mut Printers, cx, r| {
            a.busy = None;
            // What the page shows already didn't happen.
            if r.is_err() && a.open.is_some() {
                a.opts = None;
                a.read_opts(cx);
            }
            a.last = Some(match r {
                Ok(t) => (format!("{t}: done"), false),
                Err(e) => (e, true),
            });
            a.read(cx);
            cx.redraw();
        });
    }

    /// Default, options, add and remove go through luneod, which can undo them (`luneo undo`); a test page and a
    /// cancelled job can't be taken back and run directly.
    fn change(&mut self, cx: &mut C, c: Change) {
        let params = match &c {
            Change::Default(n) => json!({ "name": n, "default": true }),
            Change::Add(n) => json!({ "name": n, "added": true }),
            Change::Remove(n) => json!({ "name": n, "added": false }),
            Change::Option(n, k, v) => {
                let was = self.options().iter().find(|o| o.key == *k).map(|o| o.current.clone());
                json!({ "name": n, "option": k, "value": v, "was": was })
            }
            Change::TestPage(_) | Change::Cancel(_) => Value::Null,
        };
        let cups = self.cups.clone();
        self.work(cx, c.describe(), move || {
            if params.is_null() {
                return cups.change(&c);
            }
            desk::luneod("action.run", json!({ "name": "printers.set", "params": params }), Some(Duration::from_secs(60))).map(|_| c.describe())
        });
    }

    fn step(&mut self, cx: &mut C, i: usize, dir: i64) {
        let (Some((name, _)), None) = (self.open.clone(), &self.busy) else { return };
        let Some(o) = self.options().get(i).cloned() else { return };
        let cur = o.choices.iter().position(|c| *c == o.current).unwrap_or(0) as i64;
        let next = o.choices[(cur + dir).rem_euclid(o.choices.len() as i64) as usize].clone();
        self.change(cx, Change::Option(name.clone(), o.key.clone(), next.clone()));
        // Shows at once; should it fail, the options are read again.
        if let Some((n, opts)) = &mut self.opts
            && *n == name
        {
            opts[i].current = next;
        }
    }

    fn press(&mut self, cx: &mut C, i: usize) {
        let Some(r) = self.rows().get(i).cloned() else { return };
        let p = self.printer().cloned().unwrap_or_default();
        match r {
            Row::Setup => self.work(cx, "setting up printing · confirm with your password".into(), cups::set_up),
            Row::Printer(n) => self.go(cx, &n),
            Row::Default if p.default => self.last = Some(("already the default printer".into(), false)),
            Row::Default => self.change(cx, Change::Default(p.name)),
            Row::Opt(i) => self.step(cx, i, 1),
            Row::Keep if p.added => self.change(cx, Change::Remove(p.name)),
            Row::Keep => self.change(cx, Change::Add(p.name)),
            Row::Test => self.change(cx, Change::TestPage(p.name)),
            Row::Job(id) => self.change(cx, Change::Cancel(id)),
        }
    }

    fn refresh(&mut self, cx: &mut C) {
        self.last = None;
        self.read(cx);
        self.opts = None;
        self.read_opts(cx);
    }

    fn move_to(&mut self, i: i64) {
        self.sel = i.clamp(0, self.rows().len().saturating_sub(1) as i64) as usize;
    }

    /// Label, what it is, value, and whether the value stands out.
    fn texts(&self, r: &Row) -> (String, String, String, bool) {
        let t = |a: &str, b: &str, c: &str, on: bool| (a.to_string(), b.to_string(), c.to_string(), on);
        let p = self.printer().cloned().unwrap_or_default();
        match r {
            Row::Setup if self.cups.installed => t("Set up printing", "CUPS doesn't run: turn it on", "enter (password)", true),
            Row::Setup => t("Set up printing", "install CUPS and turn on finding network printers", "enter (password)", true),
            Row::Printer(n) => {
                let Ok(p) = self.cups.printer(n) else { return t(n, "", "", false) };
                let state = match p.state.as_str() {
                    s @ ("printing" | "stopped") => s,
                    _ => "ready",
                };
                let mut d = format!("{} · {state}", if p.added { "added" } else { "found on the network" });
                match self.cups.jobs_of(n) {
                    0 => {}
                    1 => d += " · 1 job",
                    k => d += &format!(" · {k} jobs"),
                }
                (cups::label(n), d, if p.default { "default".into() } else { String::new() }, true)
            }
            Row::Default if p.default => t("Default printer", "print dialogs pick it first", "yes", true),
            Row::Default => t("Default printer", "enter: make it the default", "no", false),
            Row::Opt(i) => {
                let Some(o) = self.options().get(*i) else { return t("", "", "", false) };
                let label = OPTION_KEYS.iter().find(|(k, _)| *k == o.key).map_or(o.key.as_str(), |(_, l)| l);
                (label.into(), "your default for this printer".into(), cups::choice_label(&o.key, &o.current), false)
            }
            Row::Keep if p.added => t("Keep in the list", "enter: remove it (it shows again while it is on the network)", "yes", false),
            Row::Keep => t("Keep in the list", "enter: add it for good, also when it is off", "no", false),
            Row::Test => t("Print a test page", "one page from CUPS", "enter", false),
            Row::Job(id) => {
                let size = self.cups.jobs.iter().find(|j| j.id == *id).map_or(String::new(), |j| format!("{} kB", j.bytes.div_ceil(1024)));
                (format!("Job {id}"), "in the queue · enter cancels it".into(), size, false)
            }
        }
    }

    fn message(&self) -> Option<&'static str> {
        if !self.known {
            Some("Looking for printers …")
        } else if self.cups.running && self.cups.printers.is_empty() {
            Some("No printer found: is it on and in the same network?")
        } else if self.open.is_some() && self.opts_reading.is_some() {
            Some("Reading the printer's options …")
        } else {
            None
        }
    }

    fn row(&mut self, c: &mut Canvas, t: &Theme, i: usize, r: &Row, y: f32, w: f32) {
        let on = i == self.sel;
        if on || self.hover == Some(Hit::Row(i)) {
            c.rrect(12.0, y, w - 24.0, ROW_H - 4.0, t.radius.min(12.0), t.surface_hi);
        }
        self.hits.push([12.0, y, w - 24.0, ROW_H - 4.0], Hit::Row(i));
        let (label, what, value, bright) = self.texts(r);
        let vx = (w * 0.55).max(w - 330.0);
        let (ly, dy) = (y + 20.0, y + 40.0);
        let (bf, sf) = (ui(t, t.fs_body, on), ui(t, t.fs_small, false));
        let label = fit(c, &label, bf, vx - PAD - 16.0);
        c.text(PAD, ly, &label, bf, t.text);
        let what = fit(c, &what, sf, vx - PAD - 16.0);
        c.text(PAD, dy, &what, sf, t.muted);
        let col = if bright { t.accent } else { t.text };
        let Row::Opt(o) = r else {
            let v = fit(c, &value, bf, w - vx - PAD - 24.0);
            c.text(vx + 24.0, y + ROW_H / 2.0 - 2.0, &v, bf, col);
            return;
        };
        let cy = y + ROW_H / 2.0 - 2.0;
        let right = w - PAD - 12.0;
        c.text(vx + 4.0, cy, "‹", bf, t.muted);
        let v = fit(c, &value, bf, right - vx - 40.0);
        c.text(vx + 24.0, cy, &v, bf, col);
        c.text(right, cy, "›", bf, t.muted);
        self.hits.push([vx - 8.0, y, 30.0, ROW_H - 4.0], Hit::Step(*o, -1));
        self.hits.push([right - 12.0, y, 32.0, ROW_H - 4.0], Hit::Step(*o, 1));
    }
}

impl luneo_kit::App for Printers {
    fn paint(&mut self, cx: &mut C, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        self.hits = Hits::default();
        c.rect(0.0, 0.0, w, h, t.surface);
        let mut x = PAD;
        if self.open.is_some() {
            c.text(x, HEAD_H / 2.0, I_BACK, icon(20.0), t.muted);
            self.hits.push([x - 10.0, HEAD_H / 2.0 - 20.0, 40.0, 40.0], Hit::Back);
            x += 36.0;
        }
        let title = self.open.as_ref().map_or("Printers".into(), |(n, _)| cups::label(n));
        let tf = ui(&t, t.fs_large, true);
        let title = fit(c, &title, tf, w - x - 70.0);
        c.text(x, HEAD_H / 2.0, &title, tf, t.text);
        c.text(w - PAD - 20.0, HEAD_H / 2.0, I_REFRESH, icon(20.0), if self.reading { t.faint } else { t.muted });
        self.hits.push([w - PAD - 30.0, HEAD_H / 2.0 - 20.0, 40.0, 40.0], Hit::Refresh);

        let rows = self.rows();
        self.sel = self.sel.min(rows.len().saturating_sub(1));
        let msg = self.message();
        let fits = (((h - HEAD_H - FOOT_H - if msg.is_some() { 36.0 } else { 0.0 }) / ROW_H) as usize).max(1);
        self.top = self.top.min(self.sel).max((self.sel + 1).saturating_sub(fits)).min(rows.len().saturating_sub(fits));
        let mut y = HEAD_H;
        for (i, r) in rows.iter().enumerate().skip(self.top).take(fits) {
            self.row(c, &t, i, r, y, w);
            y += ROW_H;
        }
        let sf = ui(&t, t.fs_small, false);
        if let Some(m) = msg {
            c.text(PAD, y + 18.0, m, sf, t.muted);
        }
        let y = h - FOOT_H;
        c.rect(PAD, y, w - 2.0 * PAD, t.border.max(1.0), t.line);
        let (s, col) = match (&self.busy, &self.last) {
            (Some(b), _) => (format!("{b} …"), t.accent),
            (None, Some((m, err))) => (m.clone(), if *err { t.warn } else { t.text }),
            _ => ("Network printers print without drivers (IPP Everywhere). Default and options are yours alone.".into(), t.muted),
        };
        let s = fit(c, &s, sf, w - 2.0 * PAD);
        c.text(PAD, y + 24.0, &s, sf, col);
        let keys = match rows.get(self.sel) {
            Some(Row::Opt(_)) => "←→ change · ↑↓ move · F5 read again · Esc printers",
            Some(Row::Printer(_)) => "Enter opens the printer · F5 look again",
            Some(Row::Setup) | None => "F5 look again",
            _ => "Enter applies · ↑↓ move · F5 read again · Esc printers",
        };
        let keys = fit(c, keys, sf, w - 2.0 * PAD);
        c.text(PAD, y + 50.0, &keys, sf, t.faint);
    }

    fn key(&mut self, cx: &mut C, e: &KeyEvent, repeat: bool) {
        cx.redraw();
        let sel = self.sel as i64;
        match e.keysym {
            Keysym::Down => self.move_to(sel + 1),
            Keysym::Up => self.move_to(sel - 1),
            Keysym::Home => self.move_to(0),
            Keysym::End => self.move_to(i64::MAX),
            Keysym::Escape | Keysym::BackSpace => self.back(),
            Keysym::F5 if !repeat => self.refresh(cx),
            Keysym::Left | Keysym::Right => match self.rows().get(self.sel) {
                Some(Row::Opt(i)) => self.step(cx, *i, if e.keysym == Keysym::Left { -1 } else { 1 }),
                Some(Row::Printer(_)) if e.keysym == Keysym::Right => self.press(cx, self.sel),
                _ => {}
            },
            // Held down it would print page after page.
            Keysym::Return | Keysym::KP_Enter | Keysym::space if !repeat => self.press(cx, self.sel),
            _ => {}
        }
    }

    fn pointer(&mut self, cx: &mut C, x: f32, y: f32, p: Pointer) {
        let hit = self.hits.at(x, y).map(|h| h.1.clone());
        match p {
            Pointer::Press { button: BTN_LEFT, .. } => match hit {
                Some(Hit::Row(i)) => {
                    self.sel = i;
                    self.press(cx, i);
                }
                Some(Hit::Step(i, d)) => self.step(cx, i, d),
                Some(Hit::Back) => self.back(),
                Some(Hit::Refresh) => self.refresh(cx),
                None => {}
            },
            Pointer::Press { button: BTN_BACK, .. } => self.back(),
            Pointer::Scroll { steps, .. } if steps != 0.0 => self.move_to(self.sel as i64 + steps.signum() as i64),
            Pointer::Leave => self.hover = None,
            Pointer::Move => {
                cx.cursor(if hit.is_some() { Shape::Pointer } else { Shape::Default });
                if self.hover == hit {
                    return;
                }
                self.hover = hit;
            }
            _ => return,
        }
        cx.redraw();
    }

    fn focus(&mut self, cx: &mut C, on: bool) {
        if on {
            // The theme may have changed, and a printer may have been switched on.
            cx.spawn(desk::theme, |_: &mut Printers, cx, t| {
                if let Some(t) = t {
                    cx.theme = t.theme();
                    cx.redraw();
                }
            });
            if self.known && self.read_at.elapsed() > Duration::from_secs(10) {
                self.read(cx);
            }
        }
        cx.redraw();
    }

    fn first_size(&self, _: f32) -> (u32, u32) {
        (820, 640)
    }
}

fn run() -> Result<(), String> {
    let mut theme = ThemeArgs::default();
    let (mut given, mut scale120) = (false, 120);
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if theme.take(&a, || args.next())? {
            given = true;
            continue;
        }
        match a.as_str() {
            "--do" => {
                once::run(&args.next().ok_or("--do needs a command")?);
                return Ok(());
            }
            "--scale120" => scale120 = args.next().and_then(|s| s.parse().ok()).ok_or("--scale120 needs a number")?,
            "-h" | "--help" => {
                println!("usage: luneo-printers [--theme T] [--override K=V]… [--scale120 N]\n       luneo-printers --do list|options|set|test_page|cancel   (parameters: JSON on stdin)");
                return Ok(());
            }
            _ => return Err(format!("unknown argument {a}")),
        }
    }
    if !given {
        theme = desk::theme().unwrap_or_default();
    }
    let o = Options {
        app_id: "luneo-printers",
        title: "Printers".into(),
        min_size: Some((420, 360)),
        theme: theme.theme(),
        scale120,
        image_budget: 1 << 20,
    };
    luneo_kit::run(o, |cx| {
        let mut a = Printers {
            cups: Cups::default(), known: false, reading: false, read_at: Instant::now(), open: None, sel: 0, top: 0, opts: None, opts_reading: None,
            busy: None, last: None, hits: Hits::default(), hover: None,
        };
        a.read(cx);
        Ok(a)
    })
    .map(|_| ())
}

fn main() {
    if let Err(e) = run() {
        eprintln!("luneo-printers: {e}");
        std::process::exit(1);
    }
}
