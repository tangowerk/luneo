//! Setup → WhatsApp (B-116): linking is the user's own decision. Unlinked, the page explains what linking means
//! (an unofficial client of WhatsApp's protocol, as a linked device like WhatsApp Web) and asks twice before it
//! starts; the pairing code is painted as a QR code to scan with the phone. Linked, it shows the account's state,
//! notifications and read receipts (`[whatsapp]`, through `config.set`) and unlinking (logs the device out and
//! deletes everything luneo stored).

use serde_json::{Value as Json, json};
use smithay_client_toolkit::seat::keyboard::Keysym;

use crate::app::{App, KeyIn};
use crate::panel::{Hit, Hits};
use crate::setup::{DETAIL_H, ROW_H, SUB_H, fit, note, selection, ui, upper};
use crate::theme::Theme;
use luneo_render::{Canvas, Rgba};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Row {
    Status,
    /// Whether the stored chats are encrypted (B-116 encryption at rest); a warning when not.
    Storage,
    Link,
    Notify,
    Receipts,
    Suggest,
    Drafts,
    MarkAi,
    Transcribe,
    Control,
    Unlink,
}

#[derive(Default)]
pub struct Page {
    sel: usize,
    /// Link or Unlink asked once: the next Enter does it.
    armed: Option<Row>,
}

impl Page {
    pub fn reset_view(&mut self) {
        self.sel = 0;
        self.armed = None;
    }
}

fn linked(app: &App) -> bool {
    let w = &app.core.whatsapp;
    app.core.config.whatsapp.enabled && !matches!(w.status.as_str(), "off" | "" | "unlinked" | "linking" | "logged_out" | "pair_failed" | "qr_expired")
}

fn rows(app: &App) -> Vec<Row> {
    if linked(app) { vec![Row::Status, Row::Storage, Row::Notify, Row::Receipts, Row::Suggest, Row::Drafts, Row::MarkAi, Row::Transcribe, Row::Control, Row::Unlink] } else { vec![Row::Status, Row::Link] }
}

/// A row's label and short description, as `paint` draws them.
fn texts(app: &App, r: Row) -> (String, String) {
    let (l, w) = match r {
        Row::Status => ("Account", "your own WhatsApp account"),
        Row::Storage => ("Stored chats", "luneo's copy on this computer"),
        Row::Link => {
            let qr = app.core.whatsapp.qr.as_ref().is_some_and(|q| q.until > std::time::Instant::now());
            (if qr { "Scan the code" } else { "Link this desktop" }, "as a linked device, like WhatsApp Web")
        }
        Row::Notify => ("Notifications", "a toast per new message, with Reply"),
        Row::Receipts => ("Read receipts", "when you open a chat"),
        Row::Suggest => ("Reply suggestions", "tab in a chat: the AI drafts your answer"),
        Row::Drafts => ("Drafts in notifications", "a new message gets a reply draft: 🤖 Send"),
        Row::MarkAi => ("Mark AI replies", "messages the AI wrote and you sent unchanged"),
        Row::Transcribe => ("Voice messages as text", "transcribed when they arrive or show"),
        Row::Control => {
            let word = &app.core.config.whatsapp.control_word;
            return ("Control from your phone".into(), format!("write \"{word} status\" in your own chat"));
        }
        Row::Unlink => ("Unlink", "log this desktop out of your account"),
    };
    (l.into(), w.into())
}

/// Setup search (KC 2026-12-11): each row's label and short description as painted, with its
/// index in `rows`.
pub fn search(app: &App) -> Vec<crate::setup::SearchRow> {
    rows(app).into_iter().enumerate().map(|(row, r)| {
        let (label, what) = texts(app, r);
        crate::setup::SearchRow { row, label, what }
    }).collect()
}

/// Selects row `i` (a search hit on this page was opened).
pub fn select(app: &mut App, i: usize) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.whatsapp;
    p.reset_view();
    p.sel = i.min(n.saturating_sub(1));
}

/// Navigation counts: (settings changed, settings).
pub fn counts(app: &App) -> (usize, usize) {
    let (c, d) = (&app.core.config.whatsapp, crate::config::WhatsappCfg::default());
    let changed =
        [c.enabled != d.enabled, c.notify != d.notify, c.read_receipts != d.read_receipts, c.suggest != d.suggest, c.drafts != d.drafts, c.mark_ai != d.mark_ai, c.transcribe != d.transcribe, c.control != d.control]
            .iter()
            .filter(|x| **x)
            .count();
    (changed, 8)
}

fn set(app: &mut App, key: &str, value: Json) {
    let call = luneo_proto::Call { name: "config.set".into(), params: json!({ "key": key, "value": value }) };
    if let Err(e) = crate::actions::run(app, call, false, false, true) {
        note(app, &e.message, true);
    }
}

fn act(app: &mut App, r: Row) {
    let armed = app.ui.setup.whatsapp.armed == Some(r);
    match r {
        Row::Status | Row::Storage => {}
        Row::Notify => {
            let v = !app.core.config.whatsapp.notify;
            set(app, "whatsapp.notify", json!(v));
        }
        Row::Receipts => {
            let v = !app.core.config.whatsapp.read_receipts;
            set(app, "whatsapp.read_receipts", json!(v));
        }
        Row::Suggest => {
            let v = !app.core.config.whatsapp.suggest;
            set(app, "whatsapp.suggest", json!(v));
        }
        Row::Drafts => {
            let v = !app.core.config.whatsapp.drafts;
            set(app, "whatsapp.drafts", json!(v));
        }
        Row::MarkAi => {
            let v = !app.core.config.whatsapp.mark_ai;
            set(app, "whatsapp.mark_ai", json!(v));
        }
        Row::Transcribe => {
            let v = !app.core.config.whatsapp.transcribe;
            set(app, "whatsapp.transcribe", json!(v));
        }
        Row::Control => {
            let v = !app.core.config.whatsapp.control;
            set(app, "whatsapp.control", json!(v));
        }
        Row::Link if !armed => app.ui.setup.whatsapp.armed = Some(r),
        Row::Link => {
            app.ui.setup.whatsapp.armed = None;
            if !app.core.config.whatsapp.enabled {
                set(app, "whatsapp.enabled", json!(true));
            }
            if let Err(e) = crate::whatsapp::link(app) {
                note(app, &e, true);
            }
        }
        Row::Unlink if !armed => app.ui.setup.whatsapp.armed = Some(r),
        Row::Unlink => {
            app.ui.setup.whatsapp.armed = None;
            match crate::whatsapp::unlink(app) {
                Ok(()) => note(app, "unlinked: the device is logged out, luneo's copy is deleted", false),
                Err(e) => note(app, &e, true),
            }
            app.ui.setup.whatsapp.sel = 0;
        }
    }
}

pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let list = rows(app);
    let n = list.len();
    let sel = app.ui.setup.whatsapp.sel.min(n - 1);
    match k.sym {
        Keysym::Down | Keysym::Up => {
            app.ui.setup.whatsapp.armed = None;
            app.ui.setup.whatsapp.sel = if k.sym == Keysym::Down { (sel + 1).min(n - 1) } else { sel.saturating_sub(1) };
        }
        Keysym::Escape if app.ui.setup.whatsapp.armed.is_some() => app.ui.setup.whatsapp.armed = None,
        Keysym::space | Keysym::Return | Keysym::KP_Enter => act(app, list[sel]),
        _ => return false,
    }
    true
}

pub fn click(app: &mut App, hit: &Hit) {
    if let Hit::SetupRow(r) = *hit {
        let again = app.ui.setup.whatsapp.sel == r;
        app.ui.setup.whatsapp.sel = r;
        if !again {
            app.ui.setup.whatsapp.armed = None;
        }
        // A toggle switches on the first click; Link and Unlink ask on the first and act on the second.
        if let Some(row) = rows(app).get(r).copied()
            && (again || matches!(row, Row::Notify | Row::Receipts | Row::Suggest | Row::Drafts | Row::MarkAi | Row::Transcribe | Row::Control | Row::Link | Row::Unlink))
        {
            act(app, row);
        }
    }
}

pub fn scroll(app: &mut App, delta: i64) {
    let n = rows(app).len();
    let p = &mut app.ui.setup.whatsapp;
    p.armed = None;
    p.sel = (p.sel as i64 + delta).clamp(0, n as i64 - 1) as usize;
}

pub fn hint(app: &App) -> &'static str {
    match (rows(app).get(app.ui.setup.whatsapp.sel), app.ui.setup.whatsapp.armed) {
        (Some(Row::Link), Some(_)) => "enter: link now, I accept the risk · esc cancel",
        (Some(Row::Link), None) => "enter link · tab sections",
        (Some(Row::Unlink), Some(_)) => "enter: unlink and delete · esc cancel",
        (Some(Row::Unlink), None) => "enter unlink · tab sections",
        (Some(Row::Notify | Row::Receipts | Row::Suggest | Row::Drafts | Row::MarkAi | Row::Transcribe | Row::Control), _) => "space on/off · tab sections",
        _ => "tab sections · esc back",
    }
}

pub fn state(app: &App) -> Json {
    json!({
        "selected": rows(app).get(app.ui.setup.whatsapp.sel).map(|r| format!("{r:?}")),
        "armed": app.ui.setup.whatsapp.armed.map(|r| format!("{r:?}")),
        "linked": linked(app),
        "storage": storage_text(app).0,
    })
}

/// Snapshot variants: "" the page as it is, "-armed" the link question.
pub fn snapshot_state(app: &mut App, which: &str) {
    let armed = which == "-armed" && !linked(app);
    let p = &mut app.ui.setup.whatsapp;
    p.sel = 0;
    p.armed = None;
    if armed {
        p.sel = 1;
        p.armed = Some(Row::Link);
    }
}

// ---------------------------------------------------------------------------------------------
// Paint

fn status_text(app: &App) -> (String, bool) {
    let w = &app.core.whatsapp;
    if !app.core.config.whatsapp.enabled {
        return ("not linked".into(), false);
    }
    let s = match w.status.as_str() {
        "connected" => {
            let (c, m) = (w.chats.len().max(w.stored.0 as usize), w.stored.1);
            let unread = crate::whatsapp::unread(app);
            if unread > 0 { format!("connected · {c} chats · {unread} unread") } else { format!("connected · {c} chats · {m} messages") }
        }
        "unlinked" | "logged_out" => "not linked".into(),
        "linking" => "waiting for the phone".into(),
        "paired" => "linked · loading the chats".into(),
        "connecting" => "connecting …".into(),
        "disconnected" => "offline · reconnecting".into(),
        "failed" => return ("luneo-wa doesn't run (journal)".into(), true),
        "store_locked" if w.store["key_lost"] == true => return ("key lost · unlink to start over".into(), true),
        "store_locked" => return ("waiting for your keyring".into(), true),
        "pair_failed" | "qr_expired" => return ("linking failed · try again".into(), true),
        s => s.to_string(),
    };
    (s, false)
}

/// The Storage row: (value, meaning, warning). Not encrypted is a visible warning (KC 2026-12-11).
pub fn storage_text(app: &App) -> (String, String, bool) {
    let st = &app.core.whatsapp.store;
    let s = |k: &str| st[k].as_str().unwrap_or("").to_string();
    if !st.is_object() {
        return ("…".into(), String::new(), false);
    }
    if st["key_lost"] == true {
        return ("key lost".into(), "your keyring no longer has the key of the stored chats: unlink to start over".into(), true);
    }
    if st["locked"] == true {
        return ("locked".into(), "encrypted, and your keyring is locked: unlock it".into(), true);
    }
    if st["on_disk"] != true {
        return ("in memory".into(), "nothing stored on this computer".into(), false);
    }
    if st["encrypted"] == true {
        return ("encrypted".into(), "the key is in your keyring (Secret Service)".into(), false);
    }
    let why = match s("keyring").as_str() {
        "locked" => "your keyring is locked: encrypted at the next start once it is unlocked".to_string(),
        "absent" => "no keyring (Secret Service) found: luneo doctor shows what is missing".to_string(),
        "error" => s("error"),
        _ if !s("error").is_empty() => s("error"),
        _ => "readable by anyone with access to your files".to_string(),
    };
    ("not encrypted".into(), why, true)
}

/// The QR code of `code`, `size` px wide, dark modules on white with a quiet zone.
fn paint_qr(c: &mut Canvas, x: f32, y: f32, size: f32, code: &str) -> bool {
    let Ok(q) = qrcode::QrCode::new(code.as_bytes()) else { return false };
    let n = q.width();
    let cells = q.to_colors();
    let quiet = 3.0;
    let m = (size / (n as f32 + 2.0 * quiet)).floor().max(1.0);
    let full = m * (n as f32 + 2.0 * quiet);
    c.rect(x, y, full, full, Rgba(255, 255, 255, 255));
    let ox = x + quiet * m;
    let oy = y + quiet * m;
    let black = Rgba(0, 0, 0, 255);
    for r in 0..n {
        // Runs of dark modules as one rect.
        let mut col = 0;
        while col < n {
            if cells[r * n + col] == qrcode::Color::Dark {
                let start = col;
                while col < n && cells[r * n + col] == qrcode::Color::Dark {
                    col += 1;
                }
                c.rect(ox + start as f32 * m, oy + r as f32 * m, (col - start) as f32 * m, m, black);
            } else {
                col += 1;
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
pub fn paint(c: &mut Canvas, t: &Theme, app: &App, lx: f32, y: f32, lw: f32, h: f32, hits: &mut Hits) {
    let p = &app.ui.setup.whatsapp;
    let list = rows(app);
    let sel = p.sel.min(list.len() - 1);
    let wc = &app.core.config.whatsapp;
    let lf = ui(t, t.fs_label, false);
    let sf = ui(t, t.fs_small, false);
    let bf = ui(t, t.fs_body, false);
    let qr = app.core.whatsapp.qr.as_ref().filter(|q| q.until > std::time::Instant::now() && !linked(app));
    // With a code on screen the rows take the left part, the code the right.
    let qr_w = if qr.is_some() { 300.0f32.min(lw * 0.42) } else { 0.0 };
    let rw = lw - qr_w;
    let vx = crate::setup::value_x(lx, lw);
    let row_h = ROW_H + 24.0;
    let mut ry = y + 6.0;
    c.text(lx + 20.0, ry + SUB_H - 9.0, &upper(t, "WhatsApp · this desktop as a linked device"), lf, t.faint);
    ry += SUB_H;
    for (i, r) in list.iter().enumerate() {
        let is_sel = i == sel;
        let cy = ry + row_h / 2.0;
        let (ly, dy) = (cy - 10.0, cy + 12.0);
        if is_sel {
            selection(c, t, lx, ry, rw, row_h);
        }
        hits.push(lx, ry, rw, row_h, Hit::SetupRow(i));
        let label_f = ui(t, t.fs_body, is_sel);
        let label = |c: &mut Canvas, s: &str| c.text(lx + 36.0, ly, s, label_f, t.text);
        let what = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, vx - lx - 50.0);
            c.text(lx + 36.0, dy, &s, sf, t.faint);
        };
        let value = |c: &mut Canvas, s: &str, col: Rgba| {
            let s = fit(c, s, bf, lx + rw - vx - 20.0);
            c.text(vx, ly, &s, ui(t, t.fs_body, is_sel), col);
        };
        let meaning = |c: &mut Canvas, s: &str| {
            let s = fit(c, s, sf, lx + rw - vx - 20.0);
            c.text(vx, dy, &s, sf, t.faint);
        };
        let toggle = |c: &mut Canvas, on: bool| crate::setup_idle::toggle(c, t, vx, ly, on);
        let armed = p.armed == Some(*r);
        match r {
            Row::Status => {
                label(c, "Account");
                what(c, "your own WhatsApp account");
                let (s, bad) = status_text(app);
                value(c, &s, if bad { t.warn } else if linked(app) { t.ok } else if is_sel { t.text } else { t.muted });
                if linked(app) {
                    meaning(c, "you always appear offline; your phone keeps ringing");
                }
            }
            Row::Storage => {
                label(c, "Stored chats");
                what(c, "luneo's copy on this computer");
                let (v, m, warn) = storage_text(app);
                value(c, &v, if warn { t.warn } else if is_sel { t.text } else { t.muted });
                meaning(c, &m);
            }
            Row::Link => {
                label(c, if qr.is_some() { "Scan the code" } else { "Link this desktop" });
                what(c, "as a linked device, like WhatsApp Web");
                if qr.is_some() {
                    value(c, "phone: Linked devices → Link a device", t.accent);
                    meaning(c, "a new code comes every 20 s; esc or leave the page to stop");
                } else if armed {
                    value(c, "enter again: link, I accept the risk", t.warn);
                    meaning(c, "esc cancels");
                } else {
                    value(c, "Link …", if is_sel { t.text } else { t.muted });
                    meaning(c, "shows a QR code to scan with your phone");
                }
            }
            Row::Notify => {
                label(c, "Notifications");
                what(c, "a toast per new message, with Reply");
                toggle(c, wc.notify);
                meaning(c, "muted and archived chats stay quiet");
            }
            Row::Receipts => {
                label(c, "Read receipts");
                what(c, "when you open a chat");
                toggle(c, wc.read_receipts);
                meaning(c, if wc.read_receipts { "senders see blue ticks" } else { "messages stay unread on the phone too" });
            }
            Row::Suggest => {
                label(c, "Reply suggestions");
                what(c, "tab in a chat: the AI drafts your answer");
                toggle(c, wc.suggest);
                let provider = app.core.config.ai.for_fn("chats").map(|(n, _)| n.to_string());
                meaning(
                    c,
                    &match (wc.suggest, provider) {
                        (_, None) => "needs an AI provider ([ai] in luneo.toml)".to_string(),
                        (true, Some(p)) => format!("the chat's last 40 messages go to {p}; you send"),
                        (false, Some(_)) => "no chat text leaves this computer".to_string(),
                    },
                );
            }
            Row::Drafts => {
                label(c, "Drafts in notifications");
                what(c, "a new message gets a reply draft: 🤖 Send");
                toggle(c, wc.drafts);
                let provider = app.core.config.ai.for_fn("chats").map(|(n, _)| n.to_string());
                meaning(
                    c,
                    &match (wc.drafts && wc.suggest, provider) {
                        (_, None) => "needs an AI provider (Setup → AI)".to_string(),
                        (true, Some(p)) => format!("one-to-one chats go to {p} when a message arrives; sent only on your click"),
                        (false, Some(_)) if wc.drafts => "needs reply suggestions on".to_string(),
                        (false, Some(_)) => "drafts only when you press tab".to_string(),
                    },
                );
            }
            Row::MarkAi => {
                label(c, "Mark AI replies");
                what(c, "messages the AI wrote and you sent unchanged");
                toggle(c, wc.mark_ai);
                meaning(c, if wc.mark_ai { "they start with 🤖" } else { "they look like your own" });
            }
            Row::Transcribe => {
                label(c, "Voice messages as text");
                what(c, "transcribed when they arrive or show");
                toggle(c, wc.transcribe);
                let ep = &app.core.config.dictation.endpoint;
                let local = ep.starts_with("http://127.0.0.1") || ep.starts_with("http://localhost");
                let m = if !wc.transcribe {
                    "voice messages stay audio only"
                } else if local {
                    "by the dictation service on this computer"
                } else {
                    "by the dictation server set in [dictation]"
                };
                meaning(c, m);
            }
            Row::Control => {
                label(c, "Control from your phone");
                let word = &wc.control_word;
                what(c, &format!("write \"{word} status\" in your own chat"));
                toggle(c, wc.control);
                let last = app.core.chatctl.log.back().map(|(_, w, o)| (w.clone(), o.split(':').next().unwrap_or("").to_string()));
                let m = if !wc.control {
                    "messages in your own chat are only shown".to_string()
                } else if let Some((w, o)) = last {
                    format!("last: {word} {w} ({o})")
                } else {
                    format!("\"{word} help\" lists the commands; nothing irreversible")
                };
                meaning(c, &m);
            }
            Row::Unlink => {
                label(c, "Unlink");
                what(c, "log this desktop out of your account");
                if armed {
                    value(c, "enter again: unlink and delete", t.warn);
                    meaning(c, "esc cancels");
                } else {
                    value(c, "Unlink …", if is_sel { t.text } else { t.muted });
                    meaning(c, "deletes luneo's copy of your chats");
                }
            }
        }
        ry += row_h;
    }
    // Before linking: what it means, in full.
    if !linked(app) && qr.is_none() {
        let mut ty = ry + 18.0;
        c.text(lx + 20.0, ty + SUB_H - 9.0, &upper(t, "Before you link"), lf, t.faint);
        ty += SUB_H + 4.0;
        let wrap = (rw - 72.0).min(820.0);
        let lh = (t.fs_body * 1.5).round();
        let bottom = y + h - DETAIL_H - 4.0;
        for (head, body) in [
            ("Unofficial.", "luneo speaks WhatsApp's protocol like WhatsApp Web does, but WhatsApp neither makes nor supports it. WhatsApp may log this desktop out or restrict your account; nobody can rule that out."),
            ("Your account only.", "Link the account that belongs to you. luneo shows its chats, notifies you and sends what you write; it never answers on its own."),
            ("Stays here.", "Your recent chats are loaded once and kept on this computer, readable only by you. Unlinking logs the desktop out and deletes luneo's copy."),
        ] {
            if ty + 2.0 * lh > bottom {
                break;
            }
            c.text(lx + 36.0, ty + lh / 2.0, head, ui(t, t.fs_body, true), t.text);
            ty += lh;
            for l in crate::palette::wrap(c, body, bf, wrap) {
                if ty + lh > bottom {
                    break;
                }
                c.text(lx + 36.0, ty + lh / 2.0, &l, bf, t.muted);
                ty += lh;
            }
            ty += 10.0;
        }
    }
    if let Some(q) = qr {
        let size = qr_w - 40.0;
        let qx = lx + rw + 10.0;
        let qy = y + 16.0;
        if !paint_qr(c, qx, qy, size, &q.code) {
            c.text(qx, qy + 20.0, "code too long", sf, t.warn);
        }
        let left = q.until.saturating_duration_since(std::time::Instant::now()).as_secs();
        let s = format!("valid {left} s more");
        c.text(qx, qy + size + 18.0, &s, sf, t.faint);
    }
    // Detail strip: what linking means.
    let dy = y + h - DETAIL_H;
    c.rect(lx + 20.0, dy, lw - 40.0, t.border.max(1.0), t.line);
    let (l1, l2): (&str, &str) = if linked(app) {
        (
            "Your chats stay on this computer, readable only by you; nothing goes to an AI unless you ask.",
            "Chats: panel → Chats, or type \"chats\" · unlink deletes everything luneo stored",
        )
    } else {
        (
            "Linking is your decision: an unofficial client, at your own risk.",
            "only your own account · recent chats are loaded once · you can unlink any time",
        )
    };
    let l1 = fit(c, l1, bf, lw - 40.0);
    c.text(lx + 20.0, dy + 24.0, &l1, bf, t.text);
    let l2 = fit(c, l2, sf, lw - 40.0);
    c.text(lx + 20.0, dy + 50.0, &l2, sf, t.faint);
}
