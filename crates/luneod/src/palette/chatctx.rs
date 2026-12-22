//! The chat's context chips (B-208 step 4): the last app's window picture, the clipboard text
//! and the marked text (primary selection). Each is off until clicked (or Alt+1/2/3); a request
//! sent with chips on reads them first, attaches them, and turns the chips off again.

use super::{Mode, search, set_note};
use crate::app::App;

/// The chips' order: last app, clipboard, marked text.
pub const APP: usize = 0;
pub const CLIP: usize = 1;
pub const SEL: usize = 2;

/// Longest text taken from the clipboard or the marked text.
const MAX_CHARS: usize = 8_000;

/// What the chips can attach on this opening.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    /// The app that had the focus before the start page: (address, label).
    pub app: Option<(String, String)>,
    /// Which chips are on.
    pub on: [bool; 3],
}

impl Ctx {
    /// The chips for an opening over `app`'s windows: all off.
    pub fn for_opening(app: &App) -> Ctx {
        let st = &app.core.wm;
        let last = crate::wmc::recent_window(st, |_| true).map(|w| {
            // The app's name, a website app's title, not a raw id (os-tester 0.7.0 F8: "chrome-iokb…").
            let named = app.ui.pal.apps.for_class(&w.app_id).map(|e| e.name.clone()).filter(|n| !n.is_empty());
            let label = match named {
                Some(n) => n,
                None if w.app_id.is_empty() || w.app_id.starts_with("chrome-") => w.title.clone(),
                None => w.app_id.clone(),
            };
            (crate::wmc::addr(w.id), label)
        });
        Ctx { app: last, on: [false; 3] }
    }
}

/// The chips to show: (index, label, on). Only those with something to attach.
pub fn chips(app: &App, ctx: &Ctx) -> Vec<(usize, String, bool)> {
    let mut v = Vec::new();
    if let Some((_, label)) = &ctx.app {
        v.push((APP, label.clone(), ctx.on[APP]));
    }
    if crate::clipboard::has_context_text(app, false) {
        v.push((CLIP, "Clipboard".to_string(), ctx.on[CLIP]));
    }
    if crate::clipboard::has_context_text(app, true) {
        v.push((SEL, "Marked text".to_string(), ctx.on[SEL]));
    }
    v
}

/// Turns chip `i` on or off (a click, Alt+1/2/3). False: no such chip now.
pub fn toggle(app: &mut App, i: usize) -> bool {
    let Some(p) = app.ui.pal.open.as_ref() else { return false };
    if !chips(app, &p.ctx).iter().any(|c| c.0 == i) {
        return false;
    }
    let p = app.ui.pal.open.as_mut().expect("checked");
    p.ctx.on[i] = !p.ctx.on[i];
    p.chat = true;
    super::draw(app);
    true
}

/// Alt+1/2/3 in the chat. True: handled.
pub fn key(app: &mut App, k: &crate::app::KeyIn) -> bool {
    use smithay_client_toolkit::seat::keyboard::Keysym;
    let chat = app.ui.pal.open.as_ref().is_some_and(|p| p.mode == Mode::All && super::chat_focus(p));
    if !chat || !k.alt || k.ctrl {
        return false;
    }
    let i = match k.sym {
        Keysym::_1 | Keysym::KP_1 => APP,
        Keysym::_2 | Keysym::KP_2 => CLIP,
        Keysym::_3 | Keysym::KP_3 => SEL,
        _ => return false,
    };
    toggle(app, i);
    true
}

/// A request from the chat's field: with chips on, their context is read and attached first.
pub fn ask(app: &mut App, text: String) {
    let Some(p) = app.ui.pal.open.as_mut() else { return };
    let ctx = std::mem::take(&mut p.ctx);
    p.ctx = Ctx { app: ctx.app.clone(), on: [false; 3] };
    p.query.clear();
    p.cursor = 0;
    let available = chips(app, &ctx);
    let want: Vec<usize> = available.iter().filter(|c| c.2).map(|c| c.0).collect();
    if want.is_empty() {
        send(app, text, None);
        return;
    }
    set_note(app, "reading the context …", false);
    let g = Gather { text, want, app: ctx.app, tags: Vec::new(), parts: Vec::new() };
    next(app, g);
}

struct Gather {
    text: String,
    /// Chips still to read.
    want: Vec<usize>,
    app: Option<(String, String)>,
    tags: Vec<String>,
    parts: Vec<String>,
}

fn next(app: &mut App, mut g: Gather) {
    let Some(i) = g.want.pop() else {
        let ctx = crate::ai::Context { tags: g.tags, text: g.parts.join("\n\n") };
        send(app, g.text, Some(ctx));
        return;
    };
    match i {
        CLIP | SEL => {
            let primary = i == SEL;
            crate::clipboard::read_context_text(app, primary, move |app, t| {
                if let Some(t) = t {
                    let t: String = t.chars().take(MAX_CHARS).collect();
                    let (tag, what) = if primary { ("marked text", "Text the user marked") } else { ("clipboard", "The user's clipboard") };
                    g.tags.push(tag.into());
                    g.parts.push(format!("{what}:\n```\n{t}\n```"));
                }
                next(app, g);
            });
        }
        _ => {
            let Some((addr, label)) = g.app.clone() else { return next(app, g) };
            let source = crate::capture::wl::Source::Window(addr);
            crate::capture::wl::grab(
                app,
                source,
                false,
                Box::new(move |app: &mut App, r| match r {
                    Ok(shot) => crate::capture::out::prepare_for_ai(app, shot, move |app, r| {
                        match r {
                            Ok((png, ocr, size)) => {
                                app.core.ai.attachment = Some((png, ocr, size));
                                g.tags.push(label.clone());
                                g.parts.push(format!("The attached picture is the window of the app {label}."));
                            }
                            Err(e) => set_note(app, format!("no picture of {label}: {e}"), true),
                        }
                        next(app, g);
                    }),
                    Err(e) => {
                        set_note(app, format!("no picture of {label}: {e}"), true);
                        next(app, g);
                    }
                }),
            );
        }
    }
}

fn send(app: &mut App, text: String, ctx: Option<crate::ai::Context>) {
    app.core.ai.context = ctx;
    match crate::ai::ask(app, &text, false, false, false) {
        Ok(_) => {
            if let Some(p) = app.ui.pal.open.as_mut() {
                p.note = None;
                p.ai_sel = 0;
                p.ai_scroll.set(0);
                p.ai_find = None;
            }
        }
        Err(e) => {
            app.core.ai.context = None;
            app.core.ai.attachment = None;
            set_note(app, e, true);
        }
    }
    search(app);
}
