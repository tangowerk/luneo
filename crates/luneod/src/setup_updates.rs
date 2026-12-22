//! Setup → System updates (B-124): what pacman would update, starting the update in a terminal,
//! the restart hint, and `[updates]` (automatic checks, feed hint). No AUR (SPEC 2026-12-18).
//! The logic lives in `updates.rs`; this is the page.

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use crate::updates;
use luneo_render::Canvas;

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// The rows as last painted: a click or Enter acts only when the row under it is still the
    /// same (a check finishing in between shifts the list).
    painted: std::cell::RefCell<Vec<Row>>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.painted.borrow_mut().clear();
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    /// Count, last check; Enter checks now.
    Status,
    /// checkupdates or fakeroot is missing: install them.
    Install,
    /// `pkexec pacman -Syu` in a terminal.
    Update,
    /// Packages updated since boot that want a restart.
    Restart,
    News,
    Pkg(usize),
    Interval,
    Notify,
}

/// Automatic check intervals offered (hours; 0 = off).
const INTERVALS: [u32; 6] = [0, 1, 3, 6, 12, 24];

fn rows(app: &App) -> Vec<Row> {
    let u = &app.core.updates;
    let mut v = vec![Row::Status];
    if u.tool == Some(false) && crate::spawn::has("pacman") && !updates::tool_missing().is_empty() {
        v.push(Row::Install);
    }
    v.push(Row::Update);
    if !u.restart.is_empty() {
        v.push(Row::Restart);
    }
    v.push(Row::News);
    v.extend((0..u.pkgs.len()).map(Row::Pkg));
    v.push(Row::Interval);
    v.push(Row::Notify);
    v
}

pub fn load(app: &mut App, nav: &str) {
    if nav != "updates" {
        return;
    }
    updates::page_opened(app);
}

pub fn counts(app: &App) -> (usize, usize) {
    let u = &app.core.updates;
    (u.pkgs.len(), 0)
}

fn set(app: &mut App, key: &str, value: Option<Json>) {
    let call = match value {
        Some(v) => luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": v }) },
        None => luneo_proto::Call { name: "config.unset".into(), params: json!({ "key": key }) },
    };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

fn set_interval(app: &mut App, step: i64) {
    let cur = app.core.config.updates.interval_hours;
    let i = INTERVALS.iter().position(|h| *h >= cur).unwrap_or(INTERVALS.len() - 1) as i64;
    let h = INTERVALS[(i + step).rem_euclid(INTERVALS.len() as i64) as usize];
    let def = crate::config::UpdatesCfg::default().interval_hours;
    set(app, "updates.interval_hours", (h != def).then_some(json!(h)));
}

fn start(app: &mut App) {
    if let Err(e) = updates::ready(app) {
        note(app, &e, true);
        return;
    }
    // The panel holds the keyboard: it closes first, so the terminal maps with the focus and
    // gets pacman's questions and the password.
    crate::palette::close(app);
    if let Err(e) = updates::run(app) {
        eprintln!("luneod: update not started: {e}");
        let msg = format!("Update not started: {e}");
        put_note_item(app, msg);
    }
}

/// The panel is closed by then: an error goes into the feed instead of the page's note line.
fn put_note_item(app: &mut App, msg: String) {
    let mut item = crate::items::needs("luneo:updates-error", "updates", "System update", msg, crate::items::Urgency::Normal);
    item.kind = crate::items::Kind::Notice;
    item.dismissable = true;
    crate::status::add_item(app, item);
}

fn press(app: &mut App, r: Row) {
    match r {
        Row::Status => updates::check(app, updates::Why::Page),
        Row::Install => crate::setup_system::install(app, updates::tool_missing().into_iter().map(String::from).collect()),
        Row::Update => start(app),
        Row::Restart => note(app, "restart when it suits you (panel → session menu)", false),
        Row::News => {
            if crate::guest() {
                note(app, "not on a guest desktop: the browser runs on the real one", true);
                return;
            }
            if crate::browser::links::via_extension(app, updates::NEWS_URL) {
                return;
            }
            let argv = crate::spawn::session_argv(&["xdg-open".into(), updates::NEWS_URL.into()]);
            if let Err(e) = crate::spawn::spawn(app, &argv, None) {
                note(app, &e, true);
            }
        }
        Row::Pkg(_) => note(app, "pacman updates everything together: Arch doesn't support partial updates", false),
        Row::Interval => set_interval(app, 1),
        Row::Notify => {
            let v = !app.core.config.updates.notify;
            set(app, "updates.notify", (v != crate::config::UpdatesCfg::default().notify).then_some(json!(v)));
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.updates.sel.min(n.saturating_sub(1));
    let row = list.get(sel).copied();
    match k.sym {
        Keysym::Down => app.ui.setup.updates.sel = (sel + 1).min(n.saturating_sub(1)),
        Keysym::Up => app.ui.setup.updates.sel = sel.saturating_sub(1),
        Keysym::Page_Down => app.ui.setup.updates.sel = (sel + 10).min(n.saturating_sub(1)),
        Keysym::Page_Up => app.ui.setup.updates.sel = sel.saturating_sub(10),
        Keysym::Left | Keysym::Right if row == Some(Row::Interval) => set_interval(app, if k.sym == Keysym::Right { 1 } else { -1 }),
        Keysym::Right if row == Some(Row::Notify) => press(app, Row::Notify),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => {
            if let Some(r) = row.filter(|r| still_shown(app, sel, *r)) {
                press(app, r);
            }
        }
        Keysym::F5 => updates::check(app, updates::Why::Page),
        _ => return false,
    }
    true
}

/// Row `i` is `r` now and was `r` when painted (what the user saw under the pointer or the
/// selection). Unpainted (snapshots, before the first frame): the current list counts.
fn still_shown(app: &App, i: usize, r: Row) -> bool {
    same_row(&app.ui.setup.updates.painted.borrow(), &rows(app), i, r)
}

fn same_row(painted: &[Row], now: &[Row], i: usize, r: Row) -> bool {
    now.get(i) == Some(&r) && (painted.is_empty() || painted.get(i) == Some(&r))
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let Some(&row) = app.ui.setup.updates.painted.borrow().get(r) else { return };
        // The list changed since the paint: the click meant another row; ignore it.
        if rows(app).get(r) != Some(&row) {
            return;
        }
        let again = app.ui.setup.updates.sel == r;
        app.ui.setup.updates.sel = r;
        if again {
            press(app, row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.updates;
    p.sel = (p.sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize;
}

fn texts(app: &App, r: Row) -> (String, String) {
    let u = &app.core.updates;
    match r {
        Row::Status => ("Updates".into(), "newer versions in the repositories".into()),
        Row::Install => ("checkupdates can't run".into(), "needs pacman-contrib and fakeroot".into()),
        Row::Update => ("Update the system".into(), "pacman -Syu in a terminal".into()),
        Row::Restart => ("Restart recommended".into(), "updated parts run in their new version after a restart".into()),
        Row::News => ("Arch Linux news".into(), "manual steps are announced there".into()),
        Row::Pkg(i) => u.pkgs.get(i).map(|p| (p.name.clone(), String::new())).unwrap_or_default(),
        Row::Interval => ("Check automatically".into(), "also after a resume, not on power saver".into()),
        Row::Notify => ("Hint in the panel".into(), "a quiet entry in the feed".into()),
    }
}

pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app)
        .into_iter()
        .enumerate()
        .filter(|(_, r)| !matches!(r, Row::Pkg(_)))
        .map(|(row, r)| {
            let (label, what) = texts(app, r);
            crate::setup::SearchRow { row, label, what }
        })
        .collect()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.updates.sel = i;
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.updates;
    match rows(app).get(p.sel) {
        Some(Row::Status) => "enter check now · f5 check now · tab sections",
        Some(Row::Install) => "enter install what checkupdates needs (password dialog) · tab sections",
        Some(Row::Update) => "enter update in a terminal (password) · f5 check again · tab sections",
        Some(Row::News) => "enter open the news in the browser · tab sections",
        Some(Row::Interval) => "←→ change · tab sections",
        Some(Row::Notify) => "enter switch · tab sections",
        _ => "↑↓ move · f5 check again · tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.updates;
    json!({
        "selected": rows(app).get(p.sel).map(|r| format!("{r:?}")),
        "rows": rows(app).len(),
    })
}

pub fn snapshot_state(app: &mut App) {
    app.ui.setup.updates.reset_view();
}

/// "checked 5 min ago", "checking …", "never checked".
fn checked_text(app: &App) -> String {
    let u = &app.core.updates;
    if u.checking {
        return "checking …".into();
    }
    if u.checked == 0 {
        return "not checked yet · enter: check now".into();
    }
    match crate::items::age(u.checked).as_str() {
        "now" => "checked just now".into(),
        a => format!("checked {a} ago · enter: check now"),
    }
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.updates;
    let u = &app.core.updates;
    let cfg = &app.core.config.updates;
    let list = rows(app);
    *p.painted.borrow_mut() = list.clone();
    let sel = p.sel.min(list.len().saturating_sub(1));
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 18.0;
    let pkg_h = ROW_H;
    let height = |r: &Row| if matches!(r, Row::Pkg(_)) { pkg_h } else { row_h };
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let head_of = |r: &Row, prev: Option<&Row>| -> Option<String> {
        match (r, prev) {
            (Row::Status, _) => Some("System".into()),
            (Row::Pkg(_), Some(Row::Pkg(_))) => None,
            (Row::Pkg(_), _) => Some(format!("Waiting · {}", u.pkgs.len())),
            (Row::Interval, _) => Some("Settings".into()),
            _ => None,
        }
    };
    let bottom = y + h - DETAIL_H;
    let mut sel_end = y + 6.0;
    for (i, r) in list.iter().enumerate().take(sel + 1) {
        sel_end += if head_of(r, i.checked_sub(1).and_then(|j| list.get(j))).is_some() { SUB_H } else { 0.0 } + height(r);
    }
    let mut ry = y + 6.0 - (sel_end - bottom).max(0.0);
    for (i, r) in list.iter().enumerate() {
        let rh = height(r);
        if let Some(head) = head_of(r, i.checked_sub(1).and_then(|j| list.get(j))) {
            if ry + SUB_H + rh > bottom {
                break;
            }
            if ry >= y {
                c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, &head), lf, t.faint);
            }
            ry += SUB_H;
        }
        if ry + rh > bottom {
            break;
        }
        if ry < y {
            ry += rh;
            continue;
        }
        let is_sel = i == sel;
        if is_sel {
            selection(c, t, lx, ry, lw, rh);
        }
        hits.push(lx, ry, lw, rh, Hit::SetupRow(i));
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        if let Row::Pkg(pi) = *r {
            let Some(pk) = u.pkgs.get(pi) else { ry += rh; continue };
            let cy = ry + rh / 2.0;
            let name = fit(c, &pk.name, vf, vx - lx - 50.0);
            c.text(lx + 36.0, cy, &name, vf, t.text);
            let (tag, tcol) = (pk.repo.clone(), t.faint);
            let tw = c.measure(&tag, sf);
            c.text(right - tw, cy, &tag, sf, tcol);
            let ver = fit(c, &format!("{} → {}", pk.old, pk.new), sf, right - tw - vx - 16.0);
            c.text(vx, cy, &ver, sf, if wants(&pk.name) { t.accent } else { vcol });
            ry += rh;
            continue;
        }
        let cy = ry + rh / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        let (label, what) = texts(app, *r);
        let label_col = if *r == Row::Restart || *r == Row::Install { t.warn } else { t.text };
        c.text(lx + 36.0, ly, &label, ui(t, t.fs_body, is_sel), label_col);
        let w = fit(c, &what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &w, sf, t.faint);
        let (value, detail, vc): (String, String, _) = match r {
            Row::Status => {
                let n = u.pkgs.len();
                let v = match (&u.error, u.tool) {
                    (_, Some(false)) => "can't check".into(),
                    (Some(_), _) if n == 0 => "check failed".into(),
                    _ if u.checked == 0 && !u.checking => "—".into(),
                    _ if n == 0 => "up to date".into(),
                    _ => format!("{n} update{}", if n == 1 { "" } else { "s" }),
                };
                let d = match (&u.error, u.tool) {
                    (_, Some(false)) => format!("missing: {}", updates::tool_missing().join(", ")),
                    (Some(e), _) => e.clone(),
                    _ => checked_text(app),
                };
                let col = if u.error.is_some() || u.tool == Some(false) { t.warn } else if n > 0 { t.accent } else { vcol };
                (v, d, col)
            }
            Row::Install => ("install".into(), format!("enter: pacman -S {} (password)", updates::tool_missing().join(" ")), vcol),
            Row::Update => match u.running {
                true => ("running …".into(), "in its terminal".into(), t.accent),
                _ if u.pkgs.is_empty() && u.tool == Some(true) && u.error.is_none() => ("nothing waiting".into(), "enter runs pacman -Syu anyway".into(), vcol),
                _ if u.pkgs.is_empty() => ("enter: start".into(), "pacman shows what it would update and asks first".into(), vcol),
                _ => ("enter: start".into(), "a terminal opens; pacman asks before it changes anything".into(), vcol),
            },
            Row::Restart => (u.restart.join(", "), "updated since this boot".into(), t.warn),
            Row::News => ("archlinux.org/news".into(), "worth a look before big updates".into(), vcol),
            Row::Interval => {
                let v = match cfg.interval_hours {
                    0 => "off".to_string(),
                    1 => "every hour".to_string(),
                    h => format!("every {h} h"),
                };
                (format!("‹ {v} ›"), "off: only when this page opens".into(), vcol)
            }
            Row::Notify => (if cfg.notify { "on" } else { "off" }.into(), "never a toast".into(), if cfg.notify { t.accent } else { vcol }),
            Row::Pkg(_) => unreachable!(),
        };
        let s = fit(c, &value, vf, right - vx);
        c.text(vx, ly, &s, vf, vc);
        let d = fit(c, &detail, sf, right - vx);
        c.text(vx, dy, &d, sf, t.faint);
        ry += rh;
    }
    // Detail strip: how updates run.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2, col) = (
        "Updates run in a terminal you see: pacman's questions stay yours, the password goes through polkit.".to_string(),
        "Arch updates everything together (no partial updates). Check the news before big updates.".to_string(),
        t.text,
    );
    let l1 = fit(c, &l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, col);
    let l2 = fit(c, &l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

fn wants(name: &str) -> bool {
    updates::wants_restart(name)
}

/// ← on the interval row changes it (true); elsewhere it goes to the navigation.
pub fn left(app: &mut App) -> bool {
    let list = rows(app);
    let sel = app.ui.setup.updates.sel.min(list.len().saturating_sub(1));
    if list.get(sel) == Some(&Row::Interval) {
        set_interval(app, -1);
        return true;
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stale_index_never_presses_another_row() {
        let painted = [Row::Status, Row::Install, Row::Update];
        let now = [Row::Status, Row::Update, Row::News];
        // Index 1 was "Install" on screen and is "Update" now: neither acts.
        assert!(!same_row(&painted, &now, 1, Row::Update));
        assert!(!same_row(&painted, &now, 1, Row::Install));
        assert!(same_row(&painted, &now, 0, Row::Status));
        assert!(same_row(&[], &now, 1, Row::Update), "nothing painted yet: the current list");
    }
}
