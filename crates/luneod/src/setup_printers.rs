//! Setup → Printers (B-125): the printers CUPS knows (added ones and driverless printers on the
//! network), the default printer, each printer's options (paper, two-sided, colour, quality), a
//! test page and the print queue. Without CUPS one row sets printing up (root helper, password).
//! The work happens in `printers.rs`; this file is the page.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::printers::{self, Change, OPTION_KEYS};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›.
const FIELDS: usize = 2;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The printer whose page is open.
    open: Option<String>,
    dsel: usize,
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Setup,
    Printer(String),
}

#[derive(Clone, Debug, PartialEq)]
enum DRow {
    Default,
    /// Index into the read options.
    Opt(usize),
    Keep,
    Test,
    Job(String),
}

fn rows(app: &App) -> Vec<Row> {
    let s = &app.core.printers;
    let mut v = Vec::new();
    if !s.installed || (s.read_once && !s.running) {
        v.push(Row::Setup);
    }
    v.extend(s.printers.iter().map(|p| Row::Printer(p.name.clone())));
    v
}

fn drows(app: &App, name: &str) -> Vec<DRow> {
    let s = &app.core.printers;
    let mut v = vec![DRow::Default];
    if let Some((n, o)) = &s.opts
        && n == name
    {
        v.extend((0..o.len()).map(DRow::Opt));
    }
    v.push(DRow::Keep);
    v.push(DRow::Test);
    v.extend(s.jobs.iter().filter(|j| j.printer == name).map(|j| DRow::Job(j.id.clone())));
    v
}

pub fn load(app: &mut App, nav: &str) {
    if nav != "printers" {
        return;
    }
    app.ui.setup.printers.open = None;
    printers::refresh(app);
}

/// A sub page is open (Tab and Esc stay on the page).
pub fn picking(app: &App) -> bool {
    app.ui.setup.printers.open.is_some()
}

fn open(app: &mut App, name: &str) {
    let p = &mut app.ui.setup.printers;
    p.open = Some(name.to_string());
    p.dsel = 0;
    if app.core.printers.opts.as_ref().is_none_or(|(n, _)| n != name) {
        app.core.printers.opts = None;
        printers::read_opts(app, name);
    }
}

/// Default, options, add and remove go through `printer.set` (journalled: `luneo undo`); a test
/// page and a cancelled job can't be undone and run directly.
fn run(app: &mut App, c: Change) {
    let params = match &c {
        Change::Default(n) => Some(json!({ "name": n, "default": true })),
        Change::Add(n) => Some(json!({ "name": n, "added": true })),
        Change::Remove(n) => Some(json!({ "name": n, "added": false })),
        Change::Option(n, k, v) => Some(json!({ "name": n, "option": k, "value": v })),
        Change::TestPage(_) | Change::Cancel(_) => None,
    };
    let what = c.describe();
    let r = match params {
        Some(params) => {
            let call = luneo_proto::Call { name: "printer.set".into(), params };
            crate::actions::run(app, call, false, false, true).map(|_| what).map_err(|e| e.message)
        }
        None => printers::change(app, c),
    };
    match r {
        Ok(what) => note(app, &format!("{what} …"), false),
        Err(e) => note(app, &e, true),
    }
}

fn press(app: &mut App, r: &Row) {
    match r {
        Row::Setup => match printers::setup(app) {
            Ok(()) => note(app, "setting up printing · confirm with your password", false),
            Err(e) => note(app, &e, true),
        },
        Row::Printer(n) => open(app, n),
    }
}

fn opt_step(app: &mut App, name: &str, i: usize, dir: i64) {
    let Some((_, opts)) = &app.core.printers.opts else { return };
    let Some(o) = opts.get(i) else { return };
    let n = o.choices.len() as i64;
    let cur = o.choices.iter().position(|c| *c == o.current).unwrap_or(0) as i64;
    let next = o.choices[((cur + dir).rem_euclid(n)) as usize].clone();
    let key = o.key.clone();
    run(app, Change::Option(name.to_string(), key, next));
}

fn dpress(app: &mut App, name: &str, r: &DRow) {
    let Some(p) = app.core.printers.printers.iter().find(|p| p.name == name).cloned() else { return };
    match r {
        DRow::Default if p.default => note(app, "already the default printer", false),
        DRow::Default => run(app, Change::Default(p.name)),
        DRow::Opt(i) => opt_step(app, name, *i, 1),
        DRow::Keep if p.added => run(app, Change::Remove(p.name)),
        DRow::Keep => run(app, Change::Add(p.name)),
        DRow::Test => run(app, Change::TestPage(p.name)),
        DRow::Job(id) => run(app, Change::Cancel(id.clone())),
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    if k.sym == Keysym::F5 {
        printers::refresh(app);
        if let Some(n) = app.ui.setup.printers.open.clone() {
            app.core.printers.opts = None;
            printers::read_opts(app, &n);
        }
        return true;
    }
    if let Some(name) = app.ui.setup.printers.open.clone() {
        let list = drows(app, &name);
        let n = list.len();
        let sel = app.ui.setup.printers.dsel.min(n.saturating_sub(1));
        match k.sym {
            Keysym::Escape | Keysym::BackSpace => app.ui.setup.printers.open = None,
            Keysym::Down => app.ui.setup.printers.dsel = (sel + 1).min(n - 1),
            Keysym::Up => app.ui.setup.printers.dsel = sel.saturating_sub(1),
            Keysym::Left | Keysym::Right => {
                if let Some(DRow::Opt(i)) = list.get(sel) {
                    opt_step(app, &name, *i, if k.sym == Keysym::Left { -1 } else { 1 });
                }
            }
            Keysym::Return | Keysym::KP_Enter | Keysym::space => {
                if let Some(r) = list.get(sel).cloned() {
                    dpress(app, &name, &r);
                }
            }
            _ => {}
        }
        return true;
    }
    let list = rows(app);
    let n = list.len();
    if n == 0 {
        return false;
    }
    let sel = app.ui.setup.printers.sel.min(n - 1);
    match k.sym {
        Keysym::Down => app.ui.setup.printers.sel = (sel + 1).min(n - 1),
        Keysym::Up => app.ui.setup.printers.sel = sel.saturating_sub(1),
        Keysym::Return | Keysym::KP_Enter | Keysym::space | Keysym::Right => press(app, &list[sel]),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Some(name) = app.ui.setup.printers.open.clone() {
        let list = drows(app, &name);
        match *hit {
            Hit::SetupRow(r) => {
                app.ui.setup.printers.dsel = r;
                if let Some(row) = list.get(r).cloned() {
                    dpress(app, &name, &row);
                }
            }
            Hit::SetupField(f) => {
                app.ui.setup.printers.dsel = f / FIELDS;
                if let Some(DRow::Opt(i)) = list.get(f / FIELDS) {
                    opt_step(app, &name, *i, if f % FIELDS == 0 { -1 } else { 1 });
                }
            }
            _ => {}
        }
        return;
    }
    if let Hit::SetupRow(r) = *hit {
        app.ui.setup.printers.sel = r;
        if let Some(row) = rows(app).get(r).cloned() {
            press(app, &row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    if let Some(name) = app.ui.setup.printers.open.clone() {
        let n = drows(app, &name).len() as i64;
        let p = &mut app.ui.setup.printers;
        p.dsel = (p.dsel as i64 + delta).clamp(0, n - 1) as usize;
        return;
    }
    let n = rows(app).len() as i64;
    let p = &mut app.ui.setup.printers;
    p.sel = (p.sel as i64 + delta).clamp(0, (n - 1).max(0)) as usize;
}

/// Navigation counts: (problems, printers).
pub fn counts(app: &App) -> (usize, usize) {
    let s = &app.core.printers;
    let problem = usize::from(s.read_once && (!s.installed || !s.running));
    (problem, s.printers.len())
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    vec![
        crate::setup::SearchRow { row: 0, label: "Printers".into(), what: "add a printer, default printer, paper, two-sided, colour, print queue".into() },
    ]
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.printers.sel = i;
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.printers;
    if let Some(name) = &p.open {
        return match drows(app, name).get(p.dsel) {
            Some(DRow::Opt(_)) => "←→ change · ↑↓ move · f5 read again · esc printers",
            Some(DRow::Job(_)) => "enter cancel this job · ↑↓ move · esc printers",
            Some(DRow::Test) => "enter print a test page · ↑↓ move · esc printers",
            _ => "enter apply · ↑↓ move · f5 read again · esc printers",
        };
    }
    match rows(app).get(p.sel) {
        Some(Row::Setup) => "enter set up printing (password) · tab sections",
        Some(Row::Printer(_)) => "enter open the printer · f5 look again · tab sections",
        None => "f5 look again · tab sections",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.printers;
    json!({
        "selected": p.sel,
        "open": p.open,
        "open_selected": p.open.as_ref().and_then(|n| drows(app, n).get(p.dsel).map(|r| format!("{r:?}"))),
        "rows": rows(app).iter().map(|r| format!("{r:?}")).collect::<Vec<_>>(),
    })
}

fn printer_detail(app: &App, p: &printers::Printer) -> String {
    let jobs = app.core.printers.jobs.iter().filter(|j| j.printer == p.name).count();
    let mut d = vec![if p.added { "added" } else { "found on the network" }.to_string()];
    d.push(match p.state.as_str() {
        "printing" => "printing".into(),
        "stopped" => "stopped".into(),
        _ => "ready".into(),
    });
    if jobs > 0 {
        d.push(format!("{jobs} job{}", if jobs == 1 { "" } else { "s" }));
    }
    d.join(" · ")
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let s = &app.core.printers;
    let pg = &app.ui.setup.printers;
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 18.0;
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let mut ry = y + 6.0;
    let bottom = y + h - DETAIL_H;
    let open = pg.open.as_ref().and_then(|n| s.printers.iter().find(|p| &p.name == n));
    let title = match open {
        Some(p) => format!("Printers › {}", printers::label(&p.name)),
        None => "Printers".into(),
    };
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, &title), lf, t.faint);
    ry += SUB_H;
    let row = |c: &mut Canvas, hits: &mut Hits, ri: usize, sel: bool, label: &str, what: &str, value: &str, accent: bool, ry: f32| {
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        if sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(ri));
        let l = fit(c, label, ui(t, t.fs_body, sel), vx - lx - 50.0);
        c.text(lx + 36.0, ly, &l, ui(t, t.fs_body, sel), t.text);
        let w = fit(c, what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &w, sf, t.faint);
        let v = fit(c, value, ui(t, t.fs_body, sel), right - vx - 24.0);
        c.text(vx + 24.0, ly, &v, ui(t, t.fs_body, sel), if accent { t.accent } else if sel { t.text } else { t.muted });
    };
    match open {
        None => {
            let list = rows(app);
            let sel = pg.sel.min(list.len().saturating_sub(1));
            for (ri, r) in list.iter().enumerate() {
                if ry + row_h > bottom {
                    break;
                }
                match r {
                    Row::Setup => {
                        let what = if s.installed { "CUPS doesn't run: turn it on" } else { "install CUPS and turn on finding network printers" };
                        row(c, hits, ri, ri == sel, "Set up printing", what, "enter (password)", true, ry);
                    }
                    Row::Printer(n) => {
                        let Some(p) = s.printers.iter().find(|p| &p.name == n) else { continue };
                        let detail = printer_detail(app, p);
                        row(c, hits, ri, ri == sel, &printers::label(&p.name), &detail, if p.default { "default" } else { "" }, p.default, ry);
                    }
                }
                ry += row_h;
            }
            let msg = if !s.read_once || (s.reading && s.printers.is_empty()) {
                Some(("looking for printers …".to_string(), false))
            } else if s.installed && s.running && s.printers.is_empty() {
                Some(("no printer found: is it on and in the same network?".to_string(), false))
            } else {
                None
            };
            if let Some((m, _)) = msg {
                {
            let s = fit(c, &m, sf, lw - 72.0);
            c.text(lx + 36.0, ry + 16.0, &s, sf, t.faint);
        }
                ry += 28.0;
            }
        }
        Some(p) => {
            let list = drows(app, &p.name);
            let sel = pg.dsel.min(list.len().saturating_sub(1));
            let opts = s.opts.as_ref().filter(|(n, _)| *n == p.name).map(|(_, o)| o.as_slice()).unwrap_or(&[]);
            for (ri, r) in list.iter().enumerate() {
                if ry + row_h > bottom {
                    break;
                }
                let is_sel = ri == sel;
                match r {
                    DRow::Default => {
                        let (v, what) = if p.default { ("yes", "print dialogs pick it first") } else { ("no", "enter: make it the default") };
                        row(c, hits, ri, is_sel, "Default printer", what, v, p.default, ry);
                    }
                    DRow::Opt(i) => {
                        let Some(o) = opts.get(*i) else { continue };
                        let label = OPTION_KEYS.iter().find(|(k, _)| *k == o.key).map_or(o.key.as_str(), |(_, l)| l);
                        row(c, hits, ri, is_sel, label, "your default for this printer", "", false, ry);
                        let cy = ry + row_h / 2.0 - 9.0;
                        let vf = ui(t, t.fs_body, is_sel);
                        let arrow = if is_sel { t.muted } else { t.faint };
                        c.text(vx, cy, "‹", vf, arrow);
                        let v = fit(c, &printers::choice_label(&o.key, &o.current), vf, 180.0);
                        c.text(vx + 24.0, cy, &v, vf, if is_sel { t.text } else { t.muted });
                        c.text(vx + 24.0 + 190.0, cy, "›", vf, arrow);
                        hits.push(vx - 6.0, ry + 4.0, 24.0, row_h - 8.0, Hit::SetupField(ri * FIELDS));
                        hits.push(vx + 200.0, ry + 4.0, 30.0, row_h - 8.0, Hit::SetupField(ri * FIELDS + 1));
                    }
                    DRow::Keep => {
                        let (v, what) = if p.added {
                            ("yes", "enter: remove it (it shows again while it is on the network)")
                        } else {
                            ("no", "enter: add it for good, also when it is off")
                        };
                        row(c, hits, ri, is_sel, "Keep in the list", what, v, false, ry);
                    }
                    DRow::Test => row(c, hits, ri, is_sel, "Print a test page", "one page from CUPS", "enter", false, ry),
                    DRow::Job(id) => {
                        let j = s.jobs.iter().find(|j| &j.id == id);
                        let size = j.map_or(String::new(), |j| format!("{} kB", j.bytes.div_ceil(1024)));
                        row(c, hits, ri, is_sel, &format!("Job {id}"), "in the queue · enter cancels it", &size, false, ry);
                    }
                }
                ry += row_h;
            }
            if s.opts_reading.as_deref() == Some(p.name.as_str()) {
                {
            let s = fit(c, "reading the printer's options …", sf, lw - 72.0);
            c.text(lx + 36.0, ry + 16.0, &s, sf, t.faint);
        }
                ry += 28.0;
            }
        }
    }
    if let Some(b) = &s.busy {
        {
            let s = fit(c, &format!("{b} …"), sf, lw - 72.0);
            c.text(lx + 36.0, ry + 16.0, &s, sf, t.accent);
        }
    } else if let Some((m, err)) = &s.last {
        {
            let s = fit(c, m, sf, lw - 72.0);
            c.text(lx + 36.0, ry + 16.0, &s, sf, if *err { t.warn } else { t.faint });
        }
    }
    let dy = bottom;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = "Printers on your network print without drivers (IPP Everywhere). Default and options are yours alone.";
    {
            let s = fit(c, l1, bf, lw - 40.0);
            c.text(lx + 20.0, dy + 24.0, &s, bf, t.text);
        }
    let l2 = "Through CUPS (lpstat, lpadmin, lpoptions); adding needs CUPS admin rights (group wheel).";
    {
            let s = fit(c, l2, sf, lw - 40.0);
            c.text(lx + 20.0, dy + 50.0, &s, sf, t.faint);
        }
}
