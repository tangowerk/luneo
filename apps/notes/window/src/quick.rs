//! The popup of Super+N: type, Enter, gone. It goes to the directory of the terminal in front or to the app in front, else to the inbox; Tab changes that.

use std::time::Duration;

use luneo_kit::draw::{fit, ui};
use luneo_kit::input::{Edit, Input};
use luneo_kit::window::keyboard::{KeyEvent, Keysym};
use luneo_kit::{Cx, Options, Paste, Pointer, desk, inside};
use luneo_notes_store::{Store, place};
use luneo_render::{Canvas, Rgba};
use serde_json::json;

const W: f32 = 560.0;

struct Quick {
    store: Store,
    input: Input,
    /// Key and name of the directory or app in front, if there is one.
    front: Option<(String, String)>,
    /// It goes to the inbox.
    inbox: bool,
    error: Option<String>,
    rect: [f32; 4],
    pressed: bool,
}

impl Quick {
    /// `task`: into the note `Tasks` there.
    fn keep(&mut self, cx: &mut Cx<Self>, task: bool) {
        let text = self.input.text().trim();
        if text.is_empty() {
            return cx.quit();
        }
        let key = self.front.as_ref().filter(|_| !self.inbox).map_or("", |f| f.0.as_str());
        match if task { self.store.add_task(&place(key), text) } else { self.store.create(&place(key), &format!("{text}\n")) } {
            Ok(_) => cx.quit(),
            // It stays open: nothing typed is lost.
            Err(e) => self.error = Some(format!("Not kept: {e}")),
        }
    }
}

impl luneo_kit::App for Quick {
    fn paint(&mut self, cx: &mut Cx<Self>, c: &mut Canvas, w: f32, h: f32) {
        let t = cx.theme;
        c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 90));
        let bw = W.min(w - 32.0);
        let f = ui(&t, 16.0, false);
        let ih = self.input.height(c, f, bw - 40.0).max(3.0 * 16.0 * 1.4);
        let bh = ih + 74.0;
        let (x, y) = ((w - bw) / 2.0, (h * 0.22).max(16.0));
        self.rect = [x, y, bw, bh];
        c.rrect(x, y, bw, bh, 14.0, t.surface);
        c.border(x, y, bw, bh, 14.0, 1.0, t.line_strong);
        self.input.paint(c, &t, f, x + 20.0, y + 18.0, bw - 40.0, true, "Note…", t.text);
        let fy = y + bh - 24.0;
        let s = ui(&t, t.fs_small, false);
        let keys = if self.front.is_some() { "Tab changes it  ·  Enter note  ·  Ctrl+Enter task" } else { "Enter note  ·  Ctrl+Enter task" };
        let kw = c.measure(keys, s);
        if let Some(e) = &self.error {
            let e = fit(c, e, s, bw - 40.0);
            c.text(x + 20.0, fy, &e, s, t.warn);
            return;
        }
        let to = self.front.as_ref().filter(|_| !self.inbox).map_or("Inbox", |f| f.1.as_str());
        let ax = c.text(x + 20.0, fy, "to ", s, t.muted);
        let room = (bw - kw - 80.0).max(60.0);
        // Of a long path the end says more.
        let mut to = to.to_string();
        while c.measure(&to, s) > room
            && let Some((_, end)) = to.trim_start_matches("…/").split_once('/').filter(|e| !e.1.is_empty())
        {
            to = format!("…/{end}");
        }
        let to = fit(c, &to, s, room);
        c.text(x + 20.0 + ax, fy, &to, s, t.accent);
        if bw > 480.0 {
            c.text(x + bw - 20.0 - kw, fy, keys, s, t.faint);
        }
    }

    fn key(&mut self, cx: &mut Cx<Self>, e: &KeyEvent, _: bool) {
        cx.redraw();
        let m = cx.mods;
        match e.keysym {
            Keysym::Escape => cx.quit(),
            // Super+N again closes it, but not with something in it.
            Keysym::n if m.logo && self.input.text().trim().is_empty() => cx.quit(),
            Keysym::Return | Keysym::KP_Enter if !m.shift => self.keep(cx, m.ctrl),
            Keysym::Tab | Keysym::ISO_Left_Tab => self.inbox = !self.inbox || self.front.is_none(),
            _ => match self.input.key(e, m) {
                Edit::Copy(s) | Edit::Cut(s) => cx.copy_text(s),
                Edit::Paste => cx.paste(),
                Edit::Changed => self.error = None,
                _ => {}
            },
        }
    }

    fn pointer(&mut self, cx: &mut Cx<Self>, x: f32, y: f32, p: Pointer) {
        match p {
            // A click beside it closes it as long as nothing would be lost.
            Pointer::Press { button: 0x110, clicks } => {
                if self.input.contains(x, y) {
                    self.pressed = true;
                    self.input.press(x, y, clicks, cx.mods.shift);
                } else if !inside(self.rect, x, y) && self.input.text().trim().is_empty() {
                    cx.quit();
                }
                cx.redraw();
            }
            Pointer::Move if self.pressed => {
                self.input.drag(x, y);
                cx.redraw();
            }
            Pointer::Release { .. } => self.pressed = false,
            _ => {}
        }
    }

    fn pasted(&mut self, cx: &mut Cx<Self>, p: Paste) {
        if let Paste::Text(t) = p {
            self.input.insert(&t);
            cx.redraw();
        }
    }
}

pub fn run(o: Options, store: Store) -> Result<(), String> {
    let v = desk::luneod("app.front", json!({ "app": "notes" }), Some(Duration::from_millis(500))).unwrap_or_default();
    let s = |k: &str| v[k].as_str().filter(|s| !s.is_empty()).map(String::from);
    let front = s("key").zip(s("name"));
    let output = s("output");
    luneo_kit::run_over(o, output.as_deref(), |_| {
        Ok(Quick { store, input: Input::new(10), inbox: front.is_none(), front, error: None, rect: [0.0; 4], pressed: false })
    })
    .map(|_| ())
}
