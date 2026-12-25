//! Setup → Date & time (B-123, the author review 2026-12-11): time zone, automatic time (NTP) and a
//! time set by hand, through systemd-timedated.
//!
//! Every change runs `timedatectl` as a child: timedated asks polkit (admin password, luneo's own
//! dialog), and luneod is the polkit agent, so it must never wait on that call itself.
//! `LUNEO_TIMEDATECTL` replaces the program (tests; a fake that records the calls).

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::hits::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::Canvas;

/// `Hit::SetupField(row * FIELDS + k)`: k = 0 ‹, 1 ›, 2 picker entry (row = entry index).
const FIELDS: usize = 4;

#[derive(Default, Clone, Debug)]
struct Info {
    zone: String,
    ntp: bool,
    can_ntp: bool,
    synced: bool,
    error: Option<String>,
}

#[derive(Default)]
pub struct Page {
    sel: usize,
    info: Option<Info>,
    zones: Vec<String>,
    pick: Option<(String, usize)>,
    /// Typing a time by hand.
    edit: Option<String>,
    /// A timedatectl call runs (password dialog).
    busy: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Zone,
    Ntp,
    Time,
}

const ROWS: [Row; 3] = [Row::Zone, Row::Ntp, Row::Time];

fn program() -> String {
    std::env::var("LUNEO_TIMEDATECTL").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "timedatectl".into())
}

fn read() -> Info {
    let out = crate::spawn::command(program()).arg("show").output();
    let Ok(o) = out else { return Info { error: Some("timedatectl is missing".into()), ..Default::default() } };
    if !o.status.success() {
        let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
        return Info { error: Some(if e.is_empty() { "systemd-timedated doesn't answer".into() } else { e }), ..Default::default() };
    }
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let get = |k: &str| text.lines().find_map(|l| l.strip_prefix(k).and_then(|r| r.strip_prefix('='))).unwrap_or("").to_string();
    Info { zone: get("Timezone"), ntp: get("NTP") == "yes", can_ntp: get("CanNTP") == "yes", synced: get("NTPSynchronized") == "yes", error: None }
}

fn zones() -> Vec<String> {
    let out = crate::spawn::command(program()).arg("list-timezones").output();
    out.map(|o| String::from_utf8_lossy(&o.stdout).lines().map(str::trim).filter(|l| !l.is_empty()).map(String::from).collect()).unwrap_or_default()
}

fn info(app: &App) -> Info {
    app.ui.setup.time.info.clone().unwrap_or_default()
}

pub fn load(app: &mut App, nav: &str) {
    if nav != "time" {
        return;
    }
    let p = &mut app.ui.setup.time;
    p.pick = None;
    p.edit = None;
    p.info = Some(read());
}

pub fn picking(app: &App) -> bool {
    let p = &app.ui.setup.time;
    p.pick.is_some() || p.edit.is_some()
}

/// Local time now as `YYYY-MM-DD HH:MM:SS`.
fn now_text() -> String {
    // SAFETY: time/localtime_r with valid pointers; tm is plain data.
    let tm = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    format!("{:04}-{:02}-{:02} {:02}:{:02}:{:02}", tm.tm_year + 1900, tm.tm_mon + 1, tm.tm_mday, tm.tm_hour, tm.tm_min, tm.tm_sec)
}

/// UTC offset of the local zone now, e.g. `UTC+1`.
fn offset_text() -> String {
    // SAFETY: as above.
    let off = unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm.tm_gmtoff
    };
    let (h, m) = (off / 3600, (off.abs() % 3600) / 60);
    if m == 0 { format!("UTC{h:+}") } else { format!("UTC{h:+}:{m:02}") }
}

unsafe extern "C" {
    fn tzset();
}

/// After a zone change: glibc keeps the zone it read first (localtime_r never re-reads
/// /etc/localtime) and reloads only when TZ names a different file; ":/etc/localtime" counts as
/// the same name as the default. So point TZ at the zone file the link resolves to now.
fn reload_zone() {
    let Ok(path) = std::fs::canonicalize("/etc/localtime") else { return };
    set_tz(&format!(":{}", path.display()));
}

fn set_tz(tz: &str) {
    // SAFETY: setenv while other threads may read the environment is a known hazard; this runs
    // only right after the user changed the zone here, on the loop thread.
    unsafe {
        std::env::set_var("TZ", tz);
        tzset();
    }
}

/// Runs `timedatectl args…` as a child; `what` names it in the notes.
fn run(app: &mut App, args: &[&str], what: &str, zone_change: bool) {
    if app.ui.setup.time.busy.is_some() {
        note(app, "still waiting for the last change", false);
        return;
    }
    // A guest would change the real machine's clock.
    if crate::guest() && std::env::var_os("LUNEO_TIMEDATECTL").is_none() {
        note(app, "not on a guest desktop: the clock is the real one", true);
        return;
    }
    let prog = program();
    let mut argv: Vec<&str> = vec![prog.as_str()];
    argv.extend_from_slice(args);
    let what_done = what.to_string();
    let r = crate::fingerprint::run(
        app,
        &argv,
        None,
        Box::new(move |app, code, out| {
            app.ui.setup.time.busy = None;
            if code == Some(0) {
                if zone_change {
                    reload_zone();
                    crate::panel::clock_changed(app);
                }
                note(app, &format!("{what_done}: done"), false);
            } else {
                let last = out.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("not changed").trim().to_string();
                let msg = if last.contains("Interactive authentication required") || last.contains("Access denied") { "not changed: no permission".to_string() } else { last };
                note(app, &msg, true);
            }
            app.ui.setup.time.info = Some(read());
            crate::panel::refresh(app);
        }),
    );
    match r {
        Ok(_) => {
            app.ui.setup.time.busy = Some(what.to_string());
            note(app, &format!("{what} · confirm with your password"), false);
        }
        Err(e) => note(app, &e, true),
    }
}

fn matches(zones: &[String], q: &str) -> Vec<String> {
    let q = q.trim().to_lowercase().replace(' ', "_");
    if q.is_empty() {
        return zones.to_vec();
    }
    let mut v: Vec<(u8, &String)> = zones
        .iter()
        .filter_map(|z| {
            let l = z.to_lowercase();
            let city = l.rsplit('/').next().unwrap_or(&l);
            let s = if city == q {
                0
            } else if city.starts_with(&q) {
                1
            } else if l.starts_with(&q) {
                2
            } else if l.contains(&q) {
                3
            } else {
                return None;
            };
            Some((s, z))
        })
        .collect();
    v.sort_by_key(|(s, _)| *s);
    v.into_iter().map(|(_, z)| z.clone()).collect()
}

/// `YYYY-MM-DD HH:MM[:SS]` or `HH:MM[:SS]` (today), as timedatectl takes it.
pub fn parse_time(s: &str) -> Option<String> {
    let s = s.trim();
    let (date, time) = match s.split_once(' ') {
        Some((d, t)) => (Some(d), t),
        None => (None, s),
    };
    let tp: Vec<&str> = time.split(':').collect();
    if !(2..=3).contains(&tp.len()) || tp.iter().any(|p| p.is_empty() || p.len() > 2 || !p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }
    let n = |p: &str| p.parse::<u32>().ok();
    let (h, m, sec) = (n(tp[0])?, n(tp[1])?, tp.get(2).and_then(|p| n(p)).unwrap_or(0));
    if h > 23 || m > 59 || sec > 59 {
        return None;
    }
    let t = format!("{h:02}:{m:02}:{sec:02}");
    match date {
        None => Some(t),
        Some(d) => {
            let dp: Vec<&str> = d.split('-').collect();
            if dp.len() != 3 || dp[0].len() != 4 {
                return None;
            }
            let (y, mo, da) = (n(dp[0])?, n(dp[1])?, n(dp[2])?);
            if !(1970..=2200).contains(&y) || !(1..=12).contains(&mo) || !(1..=31).contains(&da) {
                return None;
            }
            Some(format!("{y:04}-{mo:02}-{da:02} {t}"))
        }
    }
}

fn press(app: &mut App, r: Row) {
    let i = info(app);
    match r {
        Row::Zone => {
            if app.ui.setup.time.zones.is_empty() {
                app.ui.setup.time.zones = zones();
            }
            app.ui.setup.time.pick = Some((String::new(), 0));
        }
        Row::Ntp => {
            if !i.can_ntp {
                note(app, "no time service (systemd-timesyncd) to sync with", false);
                return;
            }
            let on = !i.ntp;
            run(app, &["set-ntp", if on { "true" } else { "false" }], if on { "automatic time on" } else { "automatic time off" }, false);
        }
        Row::Time => {
            if i.ntp {
                note(app, "turn automatic time off first, then set it by hand", false);
                return;
            }
            app.ui.setup.time.edit = Some(now_text()[..16].to_string());
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let typed = k.text.as_deref().filter(|t| !t.is_empty() && !t.chars().any(char::is_control) && !k.ctrl && !k.alt).map(str::to_string);
    if let Some(buf) = app.ui.setup.time.edit.clone() {
        match k.sym {
            Keysym::Escape => app.ui.setup.time.edit = None,
            Keysym::BackSpace => {
                let mut b = buf;
                b.pop();
                app.ui.setup.time.edit = Some(b);
            }
            Keysym::Return | Keysym::KP_Enter => match parse_time(&buf) {
                Some(t) => {
                    app.ui.setup.time.edit = None;
                    run(app, &["set-time", &t], &format!("time {t}"), false);
                }
                None => note(app, "write it as 2026-12-31 18:30 or 18:30", true),
            },
            _ => {
                if let Some(t) = typed {
                    app.ui.setup.time.edit = Some(buf + &t);
                }
            }
        }
        return true;
    }
    if let Some((q, sel)) = app.ui.setup.time.pick.clone() {
        let list = matches(&app.ui.setup.time.zones, &q);
        let n = list.len();
        let p = &mut app.ui.setup.time;
        match k.sym {
            Keysym::Escape => p.pick = None,
            Keysym::Down => p.pick = Some((q, (sel + 1).min(n.saturating_sub(1)))),
            Keysym::Up => p.pick = Some((q, sel.saturating_sub(1))),
            Keysym::Page_Down => p.pick = Some((q, (sel + 10).min(n.saturating_sub(1)))),
            Keysym::Page_Up => p.pick = Some((q, sel.saturating_sub(10))),
            Keysym::BackSpace => {
                let mut q = q;
                q.pop();
                p.pick = Some((q, 0));
            }
            Keysym::Return | Keysym::KP_Enter => {
                if let Some(z) = list.get(sel).cloned() {
                    p.pick = None;
                    run(app, &["set-timezone", &z], &format!("time zone {z}"), true);
                }
            }
            _ => {
                if let Some(t) = typed {
                    p.pick = Some((q + &t, 0));
                }
            }
        }
        return true;
    }
    let n = ROWS.len();
    let sel = app.ui.setup.time.sel.min(n - 1);
    match k.sym {
        Keysym::Down => app.ui.setup.time.sel = (sel + 1).min(n - 1),
        Keysym::Up => app.ui.setup.time.sel = sel.saturating_sub(1),
        Keysym::Left | Keysym::Right if ROWS[sel] == Row::Ntp => press(app, Row::Ntp),
        Keysym::Return | Keysym::KP_Enter | Keysym::space => press(app, ROWS[sel]),
        Keysym::F5 => app.ui.setup.time.info = Some(read()),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Some((q, _)) = app.ui.setup.time.pick.clone() {
        if let Hit::SetupField(f) = *hit
            && f % FIELDS == 2
            && let Some(z) = matches(&app.ui.setup.time.zones, &q).get(f / FIELDS).cloned()
        {
            app.ui.setup.time.pick = None;
            run(app, &["set-timezone", &z], &format!("time zone {z}"), true);
        } else {
            app.ui.setup.time.pick = None;
        }
        return;
    }
    match *hit {
        Hit::SetupRow(r) => {
            app.ui.setup.time.sel = r;
            if let Some(&row) = ROWS.get(r) {
                press(app, row);
            }
        }
        Hit::SetupField(f) => {
            app.ui.setup.time.sel = f / FIELDS;
            if ROWS.get(f / FIELDS) == Some(&Row::Ntp) {
                press(app, Row::Ntp);
            }
        }
        _ => {}
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let p = &mut app.ui.setup.time;
    if let Some((q, sel)) = p.pick.clone() {
        let n = matches(&p.zones, &q).len();
        p.pick = Some((q, (sel as i64 + delta).clamp(0, n.saturating_sub(1) as i64) as usize));
        return;
    }
    p.sel = (p.sel as i64 + delta).clamp(0, ROWS.len() as i64 - 1) as usize;
}

pub fn counts(_app: &App) -> (usize, usize) {
    (0, ROWS.len())
}

pub fn search(_app: &App) -> Vec<crate::setup::SearchRow> {
    ROWS.iter()
        .enumerate()
        .map(|(row, r)| {
            let (label, what) = texts(*r);
            crate::setup::SearchRow { row, label, what }
        })
        .collect()
}

pub fn select(app: &mut App, i: usize) {
    app.ui.setup.time.sel = i;
}

fn texts(r: Row) -> (String, String) {
    match r {
        Row::Zone => ("Time zone".into(), "where you are: clocks and dates follow it".into()),
        Row::Ntp => ("Set time automatically".into(), "keeps the clock right over the network (NTP)".into()),
        Row::Time => ("Date and time".into(), "set by hand while automatic time is off".into()),
    }
}

pub fn hint(app: &App) -> &'static str {
    let p = &app.ui.setup.time;
    if p.edit.is_some() {
        return "type the time · enter set it (password) · esc cancel";
    }
    if p.pick.is_some() {
        return "type a city · ↑↓ choose · enter set it (password) · esc cancel";
    }
    match ROWS.get(p.sel) {
        Some(Row::Zone) => "enter choose the time zone (password) · tab sections",
        Some(Row::Ntp) => "enter switch (password) · f5 read again · tab sections",
        _ => "enter set the time by hand (password) · tab sections",
    }
}

pub fn state(app: &App) -> Json {
    let p = &app.ui.setup.time;
    let i = info(app);
    json!({
        "zone": i.zone, "ntp": i.ntp, "can_ntp": i.can_ntp, "synced": i.synced, "error": i.error,
        "selected": ROWS.get(p.sel).map(|r| format!("{r:?}")),
        "busy": p.busy,
        "pick": p.pick.as_ref().map(|(q, s)| json!({ "query": q, "sel": s, "first": matches(&p.zones, q).first() })),
        "edit": p.edit,
    })
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.time;
    let i = info(app);
    let sel = p.sel.min(ROWS.len() - 1);
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let row_h = ROW_H + 18.0;
    let vx = crate::setup::value_x(lx, lw);
    let right = lx + lw - 20.0;
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "Date & time"), lf, t.faint);
    ry += SUB_H;
    let top = ry;
    for (ri, r) in ROWS.iter().enumerate() {
        let is_sel = ri == sel && p.pick.is_none();
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 9.0, cy + 11.0);
        if is_sel {
            selection(c, t, lx, ry, lw, row_h);
        }
        hits.push(lx, ry, lw, row_h, Hit::SetupRow(ri));
        let (label, what) = texts(*r);
        c.text(lx + 36.0, ly, &label, ui(t, t.fs_body, is_sel), t.text);
        let w = fit(c, &what, sf, vx - lx - 50.0);
        c.text(lx + 36.0, dy, &w, sf, t.faint);
        let vf = ui(t, t.fs_body, is_sel);
        let vcol = if is_sel { t.text } else { t.muted };
        let (value, detail): (String, String) = match r {
            Row::Zone => (if i.zone.is_empty() { "—".into() } else { i.zone.replace('_', " ") }, offset_text()),
            Row::Ntp => {
                let v = if i.ntp { "on" } else { "off" };
                let d = if !i.can_ntp {
                    "no time service installed".into()
                } else if i.ntp && i.synced {
                    "synchronized".into()
                } else if i.ntp {
                    "not synchronized yet".into()
                } else {
                    String::new()
                };
                (v.into(), d)
            }
            Row::Time => match &p.edit {
                Some(b) => (format!("{b}▏"), "YYYY-MM-DD HH:MM, or only HH:MM for today".into()),
                None => (now_text()[..16].to_string(), if i.ntp { "follows the network".into() } else { "enter to change".into() }),
            },
        };
        if *r == Row::Ntp {
            c.text(vx, ly, "‹", vf, if is_sel { t.muted } else { t.faint });
            c.text(vx + 24.0, ly, &value, vf, if i.ntp { t.accent } else { vcol });
            c.text(vx + 24.0 + 60.0, ly, "›", vf, if is_sel { t.muted } else { t.faint });
            hits.push(vx - 6.0, ry + 4.0, 110.0, row_h - 8.0, Hit::SetupField(ri * FIELDS));
        } else {
            let s = fit(c, &value, vf, right - vx - 24.0);
            c.text(vx + 24.0, ly, &s, vf, if p.edit.is_some() && *r == Row::Time { t.accent } else { vcol });
        }
        let d = fit(c, &detail, sf, right - vx - 24.0);
        c.text(vx + 24.0, dy, &d, sf, t.faint);
        ry += row_h;
    }
    if let Some(b) = &p.busy {
        let s = fit(c, &format!("{b} … (password dialog)"), sf, lw - 72.0);
        c.text(lx + 36.0, ry + 16.0, &s, sf, t.accent);
    } else if let Some(e) = &i.error {
        let s = fit(c, e, sf, lw - 72.0);
        c.text(lx + 36.0, ry + 16.0, &s, sf, t.warn);
    }
    if let Some((q, psel)) = &p.pick {
        let (px, pw) = (lx + 20.0, lw - 40.0);
        let ph = y + h - DETAIL_H - top - 8.0;
        c.rrect(px, top, pw, ph, t.radius.min(6.0), t.surface);
        c.border(px, top, pw, ph, t.radius.min(6.0), 1.0, t.line_strong);
        c.text(px + 14.0, top + 18.0, &upper(t, "Choose the time zone"), lf, t.faint);
        let qs = if q.is_empty() { "type a city …".to_string() } else { format!("{q}▏") };
        c.text(px + 14.0, top + 44.0, &qs, bf, if q.is_empty() { t.faint } else { t.text });
        let all = matches(&p.zones, q);
        let eh = 26.0;
        let first = top + 64.0;
        let n = ((ph - 72.0) / eh).floor().max(1.0) as usize;
        let start = psel.saturating_sub(n.saturating_sub(1));
        for (j, z) in all.iter().enumerate().skip(start).take(n) {
            let ey = first + (j - start) as f32 * eh;
            if j == *psel {
                selection(c, t, px + 4.0, ey, pw - 8.0, eh);
            }
            let s = fit(c, &z.replace('_', " "), bf, pw - 40.0);
            c.text(px + 18.0, ey + eh / 2.0, &s, ui(t, t.fs_body, j == *psel), t.text);
            hits.push(px, ey, pw, eh, Hit::SetupField(j * FIELDS + 2));
        }
        if all.is_empty() {
            c.text(px + 18.0, first + eh / 2.0, "no time zone matches", sf, t.faint);
        }
    }
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let l1 = fit(c, "Changing the time zone or the clock touches the system: luneo asks for your password in its own dialog.", bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, "Through systemd-timedated (timedatectl); no undo, change it back here.", sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_zones() {
        assert_eq!(parse_time("18:30").as_deref(), Some("18:30:00"));
        assert_eq!(parse_time("2026-12-31 7:05").as_deref(), Some("2026-12-31 07:05:00"));
        assert_eq!(parse_time("25:00"), None);
        assert_eq!(parse_time("2026-13-01 10:00"), None);
        assert_eq!(parse_time("10"), None);
        let z: Vec<String> = ["Europe/Berlin", "America/New_York", "Asia/Tokyo", "Europe/Bern"].iter().map(|s| s.to_string()).collect();
        assert_eq!(matches(&z, "berl")[0], "Europe/Berlin");
        assert_eq!(matches(&z, "new york"), vec!["America/New_York".to_string()]);
        assert_eq!(matches(&z, "europe").len(), 2);
    }

    #[test]
    fn zone_reload_follows_tz() {
        let off = || unsafe {
            let t = libc::time(std::ptr::null_mut());
            let mut tm: libc::tm = std::mem::zeroed();
            libc::localtime_r(&t, &mut tm);
            tm.tm_gmtoff
        };
        set_tz(":/usr/share/zoneinfo/Asia/Tokyo");
        assert_eq!(off(), 9 * 3600);
        set_tz(":/usr/share/zoneinfo/Etc/UTC");
        assert_eq!(off(), 0);
    }
}
