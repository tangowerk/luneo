//! The map's plates and labels (R4, SPEC 2026-12-16 "R4-Karte"): while luneo-wm's map is open it
//! tells every card (map_card, luneo_wm_v1 v20: output, workspace, rectangle, flags) and draws
//! the windows into them; luneod lays a bottom-layer surface over each monitor's background with
//! a dim veil, a plate under each card, the workspace's number and what is on it above, the
//! selected card outlined in the accent, a drop target tinted. No input: luneo-wm takes it all
//! while the map is open. Painted only when a card changes.

use luneo_render::{Canvas, Rgba};
use serde_json::{Value as Json, json};
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Role, Spec};
use crate::theme::Theme;

/// Flags of map_card.
const SELECTED: u32 = 1;
const SHOWN: u32 = 2;
const DROP: u32 = 4;
/// Room luneo-wm leaves above each card for its label (map.rs LABEL).
const LABEL: f32 = 30.0;
const RADIUS: f32 = 6.0;

#[derive(Clone, Debug, PartialEq)]
pub struct Card {
    pub output: String,
    pub ws: u32,
    pub rect: [i32; 4],
    pub flags: u32,
}

#[derive(Default)]
pub struct State {
    /// The cards as luneo-wm last told them (cleared when the map closes).
    pub cards: Vec<Card>,
    /// Outputs that have a surface now.
    outs: Vec<String>,
    paints: u64,
}

fn role(out: &str) -> Role {
    Role::MapView(out.to_string())
}

/// A card came in (luneo-wm batches them; `sync` follows at done).
pub fn card(app: &mut App, c: Card) {
    let cards = &mut app.ui.mapview.cards;
    match cards.iter_mut().find(|x| x.ws == c.ws) {
        Some(old) => *old = c,
        None => cards.push(c),
    }
}

/// After a batch: surfaces for the outputs with cards while the map is open, none otherwise.
pub fn sync(app: &mut App) {
    if !app.core.wm.map {
        app.ui.mapview.cards.clear();
    }
    let mut want: Vec<String> = Vec::new();
    for c in &app.ui.mapview.cards {
        if !want.contains(&c.output) {
            want.push(c.output.clone());
        }
    }
    let gone: Vec<String> = app.ui.mapview.outs.iter().filter(|o| !want.contains(o)).cloned().collect();
    for o in gone {
        app.unmap(&role(&o));
    }
    for o in &want {
        app.place(
            role(o),
            Spec {
                layer: Layer::Bottom,
                anchor: Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT,
                size: (0, 0),
                margin: [0; 4],
                keyboard: KeyboardInteractivity::None,
                input: false,
                namespace: "luneo-map",
                output: Some(o.clone()),
                tiny: false,
            },
        );
    }
    app.ui.mapview.outs = want.clone();
    for o in &want {
        paint(app, o);
    }
}

/// A surface was configured (or its scale changed).
pub fn configured(app: &mut App, out: &str) {
    paint(app, out);
}

/// What a card's label says: the workspace's name, else what its windows work on (folders of
/// their bars, else app names), at most three; and how many windows.
fn label(app: &mut App, ws: u32) -> (String, usize) {
    let ids: Vec<u32> =
        app.core.wm.windows.iter().filter(|w| w.workspace == ws && !w.minimized).map(|w| w.id).collect();
    let name = app.core.wm.workspaces.iter().find(|w| w.id == ws).map(|w| w.name.clone()).unwrap_or_default();
    if !name.is_empty() {
        return (crate::header::draw::folder_label(&name), ids.len());
    }
    let mut parts: Vec<String> = Vec::new();
    for id in &ids {
        let Some((bar, _)) = crate::header::bar_of(app, *id) else { continue };
        let p = match &bar.folder {
            Some(f) => crate::header::draw::folder_label(f),
            None => bar.app.clone(),
        };
        if !p.is_empty() && !parts.contains(&p) {
            parts.push(p);
        }
    }
    let more = parts.len().saturating_sub(3);
    parts.truncate(3);
    let mut s = parts.join(" · ");
    if more > 0 {
        s.push_str(&format!(" +{more}"));
    }
    (s, ids.len())
}

struct Shown {
    card: Card,
    slot: u32,
    text: String,
    count: usize,
}

fn paint(app: &mut App, out: &str) {
    let cards: Vec<Card> = app.ui.mapview.cards.iter().filter(|c| c.output == out).cloned().collect();
    if cards.is_empty() {
        return;
    }
    let mut shown = Vec::new();
    for c in cards {
        let slot = app.core.wm.workspaces.iter().find(|w| w.id == c.ws).map_or(0, |w| w.slot);
        let (text, count) = label(app, c.ws);
        shown.push(Shown { card: c, slot, text, count });
    }
    let t = app.theme;
    if app.present(&role(out), |_, c, w, h| draw(c, &t, &shown, w, h)) {
        app.ui.mapview.paints += 1;
    }
}

fn draw(c: &mut Canvas, t: &Theme, cards: &[Shown], w: f32, h: f32) -> crate::panel::Hits {
    // The veil keeps the background but lets the cards stand out.
    c.rect(0.0, 0.0, w, h, Rgba(0, 0, 0, 165));
    let num = crate::panel::ui(t, t.fs_body, true);
    let small = crate::panel::ui(t, t.fs_small, false);
    for s in cards {
        let [x, y, cw, ch] = s.card.rect.map(|v| v as f32);
        let f = s.card.flags;
        let empty = s.count == 0;
        c.rrect(x - 1.0, y - 1.0, cw + 2.0, ch + 2.0, RADIUS, if empty { t.surface } else { t.surface_2 });
        c.border(x - 1.0, y - 1.0, cw + 2.0, ch + 2.0, RADIUS, 1.0, if f & SHOWN != 0 { t.line_strong } else { t.line });
        if f & DROP != 0 {
            let a = t.accent;
            c.rrect(x - 1.0, y - 1.0, cw + 2.0, ch + 2.0, RADIUS, Rgba(a.0, a.1, a.2, 50));
        }
        if f & (SELECTED | DROP) != 0 {
            c.border(x - 4.0, y - 4.0, cw + 8.0, ch + 8.0, RADIUS + 3.0, 2.0, t.accent);
        }
        // The label above the card: number, then what is on it, the window count at the right.
        let cy = y - LABEL / 2.0 - 1.0;
        let ncol = if f & SHOWN != 0 { t.accent } else if empty { t.faint } else { t.text };
        let nw = c.text(x + 2.0, cy, &s.slot.to_string(), num, ncol);
        let count = if s.count > 1 { s.count.to_string() } else { String::new() };
        let cwid = if count.is_empty() { 0.0 } else { c.measure(&count, small) };
        if !count.is_empty() {
            c.text(x + cw - cwid - 2.0, cy, &count, small, t.faint);
        }
        if !s.text.is_empty() {
            let room = cw - nw - 12.0 - cwid - 10.0;
            let text = crate::header::draw::fit(c, &s.text, small, room);
            c.text(x + 2.0 + nw + 10.0, cy, &text, small, if f & SHOWN != 0 { t.text } else { t.muted });
        }
    }
    crate::panel::Hits::default()
}

pub fn state(app: &App) -> Json {
    let s = &app.ui.mapview;
    json!({
        "outputs": s.outs,
        "paints": s.paints,
        "cards": s.cards.iter().map(|c| json!({"output": c.output, "workspace": c.ws, "rect": c.rect, "flags": c.flags})).collect::<Vec<_>>(),
    })
}
