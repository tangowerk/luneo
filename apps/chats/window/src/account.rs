//! The account over the window: what linking means, the code to scan, how the link and the stored chats are, and
//! unlinking. Opened from Setup → Features, with Ctrl+, or from a window without an account.

use std::time::{Duration, Instant};

use luneo_kit::window::keyboard::Keysym;
use luneo_kit::{Cx, textedit};
use luneo_render::theme::Theme;
use luneo_render::{Canvas, Rgba};
use serde_json::{Value, json};

use crate::pop::{Pop, PopHit, panel};
use crate::{Chats, Hit, fit, ui};

/// What luneo-wa last said about it.
#[derive(Default)]
pub struct Account {
    /// The code on screen, and until when it counts.
    pub qr: Option<(String, Instant)>,
    /// How the stored chats are kept (`store` of its status).
    store: Value,
    counts: (u64, u64),
    /// The first press of Link or Unlink.
    armed: bool,
    error: Option<String>,
}

impl Account {
    pub fn status(&mut self, v: &Value) {
        if v["store"].is_object() {
            self.store = v["store"].clone();
        }
        self.counts = (v["chats"].as_u64().unwrap_or(0), v["messages"].as_u64().unwrap_or(0));
        if v["state"] != "linking" {
            self.qr = None;
        }
    }

    pub fn code(&mut self, v: &Value) {
        let secs = v["valid_s"].as_u64().unwrap_or(20);
        self.qr = v["code"].as_str().map(|c| (c.to_string(), Instant::now() + Duration::from_secs(secs)));
    }

    /// The stored chats: value, what it means, whether it is a warning.
    fn storage(&self) -> (&'static str, String, bool) {
        let st = &self.store;
        let error = st["error"].as_str().unwrap_or("").to_string();
        if st["key_lost"] == true {
            return ("key lost", "your keyring no longer has their key: unlink to start over".into(), true);
        }
        if st["locked"] == true {
            return ("locked", "encrypted, and your keyring is locked: unlock it".into(), true);
        }
        if st["on_disk"] != true {
            return ("in memory", "nothing is stored on this computer".into(), false);
        }
        if st["encrypted"] == true {
            return ("encrypted", "the key is in your keyring".into(), false);
        }
        let why = match st["keyring"].as_str().unwrap_or("") {
            "locked" => "your keyring is locked: encrypted at the next start once it is unlocked".into(),
            "absent" => "no keyring found: luneo doctor shows what is missing".into(),
            _ if !error.is_empty() => error,
            _ => "readable by anyone with access to your files".into(),
        };
        ("not encrypted", why, true)
    }
}

const BEFORE: [(&str, &str); 3] = [
    ("Unofficial.", "luneo speaks WhatsApp's protocol like WhatsApp Web does, but WhatsApp neither makes nor supports it. WhatsApp may log this desktop out or restrict your account; nobody can rule that out."),
    ("Your account only.", "Link the account that belongs to you. luneo shows its chats, notifies you and sends what you write; it never answers on its own."),
    ("Stays here.", "Your recent chats are loaded once and kept on this computer, readable only by you. Unlinking logs the desktop out and deletes luneo's copy."),
];

impl Chats {
    fn linked(&self) -> bool {
        !matches!(self.state.as_str(), "" | "unlinked" | "linking" | "logged_out" | "pair_failed" | "qr_expired" | "store_locked")
    }

    /// Something to unlink: also stored chats whose key is gone.
    fn unlinks(&self) -> bool {
        self.linked() || self.state == "store_locked"
    }

    pub fn show_account(&mut self, cx: &mut Cx<Self>) {
        self.close_pop(cx);
        self.account.armed = false;
        self.account.error = None;
        self.pop = Some(Pop::Account);
    }

    /// Link or Unlink: the first press asks, the second does it.
    pub fn account_press(&mut self, cx: &mut Cx<Self>) {
        if self.account.qr.is_some() || !self.wa.up() {
            return;
        }
        if !std::mem::replace(&mut self.account.armed, true) {
            return;
        }
        self.account.armed = false;
        self.account.error = None;
        let unlink = self.unlinks();
        self.wa.ask(json!({ "cmd": if unlink { "unlink" } else { "link" } }), |a, _, v| {
            if v["ok"] != true {
                a.account.error = v["error"].as_str().map(crate::sentence);
            }
        });
        cx.redraw();
    }

    pub fn account_key(&mut self, cx: &mut Cx<Self>, k: Keysym) {
        match k {
            Keysym::Return | Keysym::KP_Enter => self.account_press(cx),
            Keysym::Escape if self.account.armed => self.account.armed = false,
            Keysym::Escape => self.close_pop(cx),
            _ => {}
        }
    }
}

fn state_text(a: &Chats) -> (String, bool) {
    let (c, m) = a.account.counts;
    match a.state.as_str() {
        "connected" => (format!("connected · {c} chats · {m} messages"), false),
        "" if !a.wa.up() => ("the chat service doesn't run".into(), true),
        "" | "unlinked" => ("not linked".into(), false),
        "logged_out" => ("the phone removed this desktop".into(), true),
        "linking" => ("waiting for the phone".into(), false),
        "paired" => ("linked · loading the chats".into(), false),
        "disconnected" => ("offline · reconnecting".into(), false),
        "store_locked" => ("waiting for your keyring".into(), true),
        "pair_failed" | "qr_expired" => ("linking failed · try again".into(), true),
        "outdated" => ("WhatsApp refuses this version: update luneo".into(), true),
        _ => ("connecting …".into(), false),
    }
}

pub fn paint(a: &mut Chats, cx: &mut Cx<Chats>, c: &mut Canvas, t: &Theme, win: [f32; 2]) {
    c.rect(0.0, 0.0, win[0], win[1], Rgba(0, 0, 0, 150));
    let (bf, sf, head) = (ui(t, t.fs_body, false), ui(t, t.fs_small, false), ui(t, t.fs_body, true));
    let w = (win[0] - 24.0).min(600.0);
    let col = w - 48.0;
    let line = (t.fs_body * 1.5).round();
    a.account.qr.take_if(|q| q.1 < Instant::now());
    let qr = a.account.qr.clone();
    let before = !a.unlinks() && qr.is_none();
    let texts: Vec<(&str, Vec<String>)> = BEFORE
        .iter()
        .filter(|_| before)
        .map(|(h, b)| (*h, textedit::wrap_by(b, col, |s| c.measure(s, bf)).into_iter().map(|(x, y)| b[x..y].trim_end().to_string()).collect()))
        .collect();
    let size = (win[1] - 250.0).clamp(180.0, 300.0);
    let inner = if qr.is_some() { size + 62.0 } else { texts.iter().map(|(_, l)| (l.len() + 1) as f32 * line + 8.0).sum() };
    let h = 156.0 + inner + if qr.is_some() { 0.0 } else { 58.0 };
    let (x, y) = ((win[0] - w) / 2.0, ((win[1] - h) / 2.0).max(8.0));
    panel(c, t, [x, y, w, h]);
    a.hits.push([x, y, w, h], Hit::Pop(PopHit::Panel));
    let lx = x + 24.0;
    c.text(lx, y + 28.0, "WhatsApp · this desktop as a linked device", head, t.text);
    let row = |c: &mut Canvas, y: f32, l: &str, v: &str, what: &str, warn: bool| {
        c.text(lx, y, l, bf, t.muted);
        let (v, what) = (fit(c, v, bf, col - 130.0), fit(c, what, sf, col - 130.0));
        c.text(lx + 130.0, y, &v, bf, if warn { t.warn } else { t.text });
        c.text(lx + 130.0, y + 19.0, &what, sf, t.faint);
    };
    let (s, warn) = state_text(a);
    let what = if a.linked() { "you always appear offline; your phone keeps ringing" } else { "your own account, like WhatsApp Web" };
    row(c, y + 64.0, "Account", &s, what, warn);
    let (v, what, warn) = a.account.storage();
    row(c, y + 110.0, "Stored chats", v, &what, warn);
    let mut ty = y + 156.0;
    if let Some((code, until)) = qr {
        if !code_box(c, x + (w - size) / 2.0, ty, size, &code) {
            crate::centred(c, x + w / 2.0, ty + size / 2.0, "The code is too long to show", bf, t.warn);
        }
        crate::centred(c, x + w / 2.0, ty + size + 18.0, "On your phone: Linked devices → Link a device", bf, t.text);
        let left = until.saturating_duration_since(Instant::now()).as_secs();
        crate::centred(c, x + w / 2.0, ty + size + 40.0, &format!("a new code in {left} s"), sf, t.faint);
        cx.after(Duration::from_secs(1), |_, cx| cx.redraw());
        return;
    }
    for (h, l) in &texts {
        c.text(lx, ty + line / 2.0, h, head, t.text);
        ty += line;
        for l in l {
            c.text(lx, ty + line / 2.0, l, bf, t.muted);
            ty += line;
        }
        ty += 8.0;
    }
    let s = match (a.unlinks(), a.account.armed) {
        (false, false) => "Link this desktop …",
        (false, true) => "Again: link it, I accept the risk",
        (true, false) => "Unlink …",
        (true, true) => "Again: unlink and delete luneo's copy",
    };
    let bw = c.measure(s, bf) + 32.0;
    let (bg, fg) = if a.account.armed { (t.warn, Rgba::hex(0x000000)) } else if a.unlinks() { (t.surface_hi, t.text) } else { (t.accent, t.on_accent) };
    c.rrect(lx, ty + 4.0, bw, 36.0, 10.0, bg);
    c.text(lx + 16.0, ty + 22.0, s, bf, fg);
    a.hits.push([lx, ty + 4.0, bw, 36.0], Hit::Pop(PopHit::Account));
    if let Some(e) = &a.account.error {
        let e = fit(c, e, sf, col - bw - 14.0);
        c.text(lx + bw + 14.0, ty + 22.0, &e, sf, t.warn);
    }
}

/// The code, dark on white with a quiet zone.
fn code_box(c: &mut Canvas, x: f32, y: f32, size: f32, code: &str) -> bool {
    let Ok(q) = qrcode::QrCode::new(code.as_bytes()) else { return false };
    let (n, cells, quiet) = (q.width(), q.to_colors(), 3.0);
    let m = (size / (n as f32 + 2.0 * quiet)).floor().max(1.0);
    let full = m * (n as f32 + 2.0 * quiet);
    let (x, y) = ((x + (size - full) / 2.0).round(), y.round());
    c.rect(x, y, full, full, Rgba(255, 255, 255, 255));
    for r in 0..n {
        // Runs of dark modules as one rect.
        let mut col = 0;
        while col < n {
            let run = cells[r * n + col..(r + 1) * n].iter().take_while(|k| **k == qrcode::Color::Dark).count();
            if run > 0 {
                c.rect(x + (quiet + col as f32) * m, y + (quiet + r as f32) * m, run as f32 * m, m, Rgba(0, 0, 0, 255));
            }
            col += run.max(1);
        }
    }
    true
}
