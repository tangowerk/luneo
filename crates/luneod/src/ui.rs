//! Toasts, the card's feed interaction (notification menu, inline reply, activation) and the
//! routing of pointer and keyboard input to the card ([`crate::card`]) and toasts.

use std::time::{Duration, Instant};

use calloop::RegistrationToken;
use calloop::timer::{TimeoutAction, Timer};
use serde_json::json;
use smithay_client_toolkit::seat::keyboard::Keysym;
use smithay_client_toolkit::shell::wlr_layer::{Anchor, KeyboardInteractivity, Layer};

use crate::app::{App, Input, KeyIn, Role, Spec};
use crate::items::{Kind, Target, Urgency};
use crate::osd::{self, Phase};
use crate::panel::{self, Hit, RowUi};
use crate::{actions, card, ipc, palette};

/// After hovering a toast, it stays at least this long.
const TOAST_AFTER_HOVER: Duration = Duration::from_secs(2);

/// Entry of a notification's menu (Tab on a feed row).
#[derive(Clone, Debug)]
enum MenuEntry {
    Open,
    Action(String),
    Reply,
    Mute(String),
    Dismiss,
}

struct Menu {
    id: String,
    entries: Vec<(String, MenuEntry)>,
    sel: usize,
}

struct Toast {
    id: String,
    /// None: stays (urgent).
    until: Option<Instant>,
}

#[derive(Default)]
pub struct Ui {
    /// Music search and player (B-100).
    pub music: crate::music::State,
    /// Chats mode (B-116).
    pub chats: crate::chats::Ui,
    /// Screensaver (B-059).
    pub saver: crate::saver::State,
    /// Folders, git, notes of apps (B-199).
    pub appinfo: crate::appinfo::State,
    /// The portal's file chooser (B-173).
    pub fc: crate::filechooser::State,
    pub files: crate::files::State,
    /// Hot corners (B-098).
    pub corners: crate::corners::State,
    /// The frame: the column with the app list (B-199).
    pub frame: crate::frame::State,
    /// Picture-in-picture of apps (crate::pip) and a drag's drop outline (global logical).
    pub pip: crate::pip::State,
    pub pip_drop: Option<(i32, i32, u32, u32)>,
    /// "While you were away" digest (B-060).
    pub digest: crate::notify::digest::State,
    /// Quiet notifications shown one by one instead of folded into one line (B-060).
    pub quiet_open: bool,
    /// Selected feed row (index into the sorted items) while the card's selection is there.
    pub sel: Option<usize>,
    toasts: Vec<Toast>,
    /// The monitor an agent asked the next toast for (panel:item_add / notify:send `output`).
    pub toast_to: Option<String>,
    toast_timer: Option<RegistrationToken>,
    toast_phase: Phase,
    toast_anim: Option<RegistrationToken>,
    toast_hover: bool,
    /// A new toast stack waits up to [`TOAST_IMAGE_WAIT`] for its images (B-010).
    toast_wait: Option<RegistrationToken>,
    toast_waited: bool,
    pub pal: palette::State,
    /// luneo apps (B-199 2b): pages as toplevels of their own.
    pub pages: crate::pages::State,
    pub dual: crate::dualview::State,
    pub tabdrag: crate::tabdrag::State,
    pub clipcard: crate::clipcard::State,
    pub clipedit: Option<crate::clipedit::Edit>,
    pub browser: crate::browser::State,
    pub card: card::State,
    /// Setup mode of the panel (M12b).
    pub setup: crate::setup::State,
    menu: Option<Menu>,
    /// Inline reply being typed: (item id, text).
    reply: Option<(String, String)>,
    /// Countdown before a dictated reply is sent: (seconds left, timer).
    reply_send: Option<(u8, RegistrationToken)>,
    /// Workspaces + windows overview (M11b).
    pub ov: crate::overview::State,
    /// Keyboard selection in the agents block (inside Area::Right, above the feed).
    pub agent_sel: Option<usize>,
    /// Focused button on the selected agent card (Tab cycles).
    pub agent_btn: usize,
    /// First session shown in the agents column (it scrolls) and the column's last rectangle.
    pub agent_first: std::cell::Cell<usize>,
    pub agent_rect: std::cell::Cell<[f32; 4]>,
    /// The start page's lead (the question shown large): it stays while it waits.
    pub front_lead: std::cell::Cell<Option<crate::card::LeadKey>>,
    /// The notifications' place in the card (wheel) and their first shown row.
    pub feed_rect: std::cell::Cell<[f32; 4]>,
    pub feed: crate::panel::FeedScroll,
    /// Open "Keep this display setting?" question (M12c).
    pub keep: Option<crate::monitors::Keep>,
    /// Bluetooth pairing question (M11c).
    pub bt_prompt: Option<crate::bluetooth::Prompt>,
    /// The approval popup's questions (B-215).
    pub approve: crate::approve::State,
    /// Outputs seen since start (None before the first monitor list): new ones get a hint.
    pub seen_outputs: Option<std::collections::HashSet<String>>,
}

impl Ui {
    /// Drops an open notification menu and reply field.
    pub fn menu_clear(&mut self) {
        self.menu = None;
        self.reply = None;
    }
}

pub fn row_ui(app: &App) -> RowUi {
    let (_, quiet) = feed_split(app);
    let quiet = (!quiet.is_empty() && !app.ui.quiet_open).then(|| {
        let mut apps: Vec<&str> = Vec::new();
        for i in &quiet {
            let a = i.notif.as_ref().map_or(i.source.as_str(), |n| n.app.as_str());
            if !a.is_empty() && !apps.contains(&a) {
                apps.push(a);
            }
        }
        let more = if apps.len() > 3 { ", …" } else { "" };
        (quiet.len(), format!("{}{more}", apps.iter().take(3).copied().collect::<Vec<_>>().join(", ")))
    });
    RowUi {
        menu: app.ui.menu.as_ref().map(|m| (m.id.clone(), m.entries.iter().map(|e| e.0.clone()).collect(), m.sel)),
        reply: app.ui.reply.clone(),
        reply_send: app.ui.reply_send.as_ref().map(|r| r.0),
        media: crate::media::view(app),
        no_preview: false,
        quiet,
        quiet_open: app.ui.quiet_open,
        can_summarize: app.core.config.ai.active().is_some(),
    }
}

/// The feed's items (sorted) and the quiet notifications folded out of it (B-060).
fn feed_split(app: &App) -> (Vec<&crate::items::Item>, Vec<&crate::items::Item>) {
    let all = app.core.items.sorted();
    if app.ui.quiet_open || !app.core.config.notify.triage {
        return (all, Vec::new());
    }
    all.into_iter().partition(|i| i.notif.as_ref().is_none_or(|n| n.triage != crate::notify::triage::Triage::Quiet))
}

/// The feed's rows as shown: quiet notifications left out while folded.
pub fn feed(app: &App) -> Vec<&crate::items::Item> {
    feed_split(app).0
}

/// Selectable feed rows: the items plus the fold line of the quiet ones.
pub fn feed_len(app: &App) -> usize {
    let (v, q) = feed_split(app);
    v.len() + usize::from(!q.is_empty())
}

/// The selected feed row is the fold line.
pub fn fold_selected(app: &App) -> bool {
    let (v, q) = feed_split(app);
    !q.is_empty() && app.ui.sel == Some(v.len())
}

pub fn toggle_quiet(app: &mut App) {
    app.ui.quiet_open = !app.ui.quiet_open;
    card::items_changed(app);
}

/// Repaint after configure / scale change.
pub fn redraw(app: &mut App, role: &Role) {
    match role {
        Role::Card | Role::Catcher => card::redraw(app),
        Role::Toast => toast_frame(app),
        Role::Corner(..) => crate::corners::redraw(app, role),
        Role::FrameList(_) => crate::frame::redraw(app, role),
        Role::Page(_) => crate::pages::redraw(app, role),
        Role::DualTag(_) | Role::DualDrop(_) => crate::dualview::redraw(app, role),
        Role::AppPip(_) => crate::pip::redraw(app, role),
        Role::PipDrop(_) => crate::pip::redraw_drop(app, role),
        Role::StartShadow(_) => crate::card::shadow::redraw(app, role),
        // A (re)configured saver paints at once; the timer keeps it going.
        Role::Saver(n) => crate::saver::configured(app, &n.clone()),
        Role::FileChooser(..) => crate::filechooser::configured(app),
        Role::World(..) => {}
        Role::NoteEdit(..) => crate::appinfo::note::configured(app),
        Role::ClipEdit(..) => crate::clipedit::configured(app),
        Role::Osd
        | Role::Background(_)
        | Role::Capture(_)
        | Role::CapturePill
        | Role::AgentPill(_)
        | Role::AgentRing
        | Role::AgentTag
        | Role::RecPill(_)
        | Role::CamBubble(_)
        | Role::Preview(_)
        | Role::Pip(_)
        | Role::Keep(_)
        | Role::BtPrompt(_)
        | Role::Approve(_)
        | Role::BrowserAddr(_)
        | Role::AddrCatcher(_) => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Items and toasts

/// Items changed; `new` is an item to toast (new or escalated).
pub fn items_changed(app: &mut App, new: Option<&str>) {
    crate::frame::touch(app);
    card::shadow::touch(app);
    crate::notify::sync(app);
    app.gc_raw_images();
    let items = &app.core.items;
    if app.ui.menu.as_ref().is_some_and(|m| items.get(&m.id).is_none()) {
        app.ui.menu = None;
    }
    if app.ui.reply.as_ref().is_some_and(|r| items.get(&r.0).is_none()) {
        app.ui.reply = None;
    }
    app.ui.toasts.retain(|t| items.get(&t.id).is_some());
    if let Some(id) = new
        && !card::is_open(app)
        && let Some(it) = app.core.items.get(id)
    {
        let urgent = it.urgency == Urgency::Urgent;
        // Do not disturb holds every toast but urgent ones; notifications decide that in
        // notify::show, items (agents, system notices) here.
        if !urgent && it.notif.is_none() && crate::games::quiet(app) {
            card::items_changed(app);
            sync_toasts(app);
            ipc::broadcast(app, "items", json!(app.core.items.all()));
            return;
        }
        let ms = app.core.config.panel.toast_ms as u64;
        app.ui.toasts.retain(|t| t.id != id);
        let until = (!urgent).then(|| Instant::now() + Duration::from_millis(ms));
        app.ui.toasts.insert(0, Toast { id: id.to_string(), until });
        app.ui.toasts.truncate(app.core.config.panel.toast_max.max(1) as usize);
    }
    card::items_changed(app);
    sync_toasts(app);
    let list = json!(app.core.items.all());
    ipc::broadcast(app, "items", list);
}

/// Gives item `id`'s toast (if shown and not urgent) its own duration from now.
pub fn retime_toast(app: &mut App, id: &str, ms: u32) {
    let Some(t) = app.ui.toasts.iter_mut().find(|t| t.id == id) else { return };
    if t.until.is_none() {
        return;
    }
    t.until = Some(Instant::now() + Duration::from_millis(ms as u64));
    schedule_toast_expiry(app);
}

/// Whether item `id` is on screen as a toast, and on which output.
pub fn toast_on(app: &App, id: &str) -> Option<String> {
    app.ui.toasts.iter().any(|t| t.id == id).then(|| app.surface_output(&Role::Toast).map(String::from).or(app.output.clone()).unwrap_or_default())
}

/// Removes all toasts (the card opened).
pub fn clear_toasts(app: &mut App) {
    app.ui.toasts.clear();
    sync_toasts(app);
}

fn toast_spec(app: &mut App, output: Option<String>) -> Spec {
    let t = app.theme;
    let (x, y) = panel::toast_box(&t);
    let ids: Vec<String> = app.ui.toasts.iter().map(|t| t.id.clone()).collect();
    let scale = app.output_scale(output.as_deref());
    let h = app.measure(scale, |app, c| {
        let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
        panel::paint_toasts(c, &t, &items, x, y, 1.0).0
    });
    let (_, _, below) = panel::shadow_room(&t);
    Spec {
        layer: Layer::Overlay,
        anchor: Anchor::TOP | Anchor::RIGHT,
        size: (panel::column_surface_w(&t), (y + h + below.max(t.motion.enter_y)).ceil() as u32),
        margin: [panel::toast_top(&t) as i32, 0, 0, 0],
        keyboard: KeyboardInteractivity::None,
        input: true,
        namespace: "luneo-toast",
        output,
        tiny: false,
    }
}

/// Whether a toast stack placed by `spec` (top right of its output) would be in a recording.
fn recorded(app: &App, spec: &Spec) -> bool {
    let Some(out) = spec.output.clone().or(app.output.clone()) else { return false };
    let Some(o) = crate::capture::user_outputs(app).into_iter().find(|o| o.name == out) else { return false };
    let (w, h) = (spec.size.0 as f64, spec.size.1 as f64);
    crate::capture::video::records(app, &out, (o.w - w, spec.margin[0] as f64, w, h))
}

fn sync_toasts(app: &mut App) {
    if let Some(t) = app.ui.toast_timer.take() {
        app.handle().remove(t);
    }
    if app.ui.toasts.is_empty() {
        let visible = !matches!(app.ui.toast_phase, Phase::Hidden | Phase::Leaving(_));
        if visible {
            if app.is_mapped(&Role::Toast) && !card::is_open(app) {
                app.ui.toast_phase = Phase::Leaving(app.anim_start());
                toast_frame(app);
            } else {
                app.ui.toast_phase = Phase::Hidden;
                app.unmap(&Role::Toast);
            }
        }
        return;
    }
    // Stay on the output the toast is on while visible; new stacks go to the focused one.
    let shown = matches!(app.ui.toast_phase, Phase::Shown | Phase::Entering(_));
    // An output asked for by name (item_add output) is meant: it shows there even while recorded
    // (Take 10 #92: the agent recording eDP-1 asked for its closing toast there).
    let asked = app.ui.toast_to.take();
    let output = if let Some(o) = asked.clone() {
        Some(o)
    } else if shown && app.has_surface(&Role::Toast) {
        app.surface_output(&Role::Toast).map(String::from).or(app.output.clone())
    } else {
        app.output.clone()
    };
    let mut spec = toast_spec(app, output);
    // Never into a running recording: another monitor takes the stack, or it waits in the
    // panel when every monitor is recorded.
    if asked.is_none() && recorded(app, &spec) {
        let others: Vec<String> = app.user_output_names();
        let mut moved = false;
        for o in others {
            let alt = toast_spec(app, Some(o));
            if !recorded(app, &alt) {
                spec = alt;
                moved = true;
                break;
            }
        }
        if !moved {
            app.ui.toasts.clear();
            app.ui.toast_phase = Phase::Hidden;
            app.unmap(&Role::Toast);
            return;
        }
    }
    // A fresh stack (nothing on screen) waits briefly for icons and images, so the toast
    // doesn't appear with a monogram that turns into the icon a frame later (B-010).
    if matches!(app.ui.toast_phase, Phase::Hidden) && !app.ui.toast_waited && app.images.pending_count() > 0 {
        if app.ui.toast_wait.is_none() {
            app.ui.toast_wait = app
                .handle()
                .insert_source(Timer::from_duration(TOAST_IMAGE_WAIT), |_, _, app: &mut App| {
                    app.ui.toast_wait = None;
                    app.ui.toast_waited = true;
                    sync_toasts(app);
                    TimeoutAction::Drop
                })
                .ok();
        }
        if app.ui.toast_wait.is_some() {
            return;
        }
    }
    if let Some(t) = app.ui.toast_wait.take() {
        app.handle().remove(t);
    }
    app.ui.toast_waited = false;
    let mapped_same = app.is_mapped(&Role::Toast) && app.surface_output(&Role::Toast) == spec.output.as_deref();
    app.place(Role::Toast, spec);
    match app.ui.toast_phase {
        Phase::Hidden | Phase::Pending if !mapped_same => app.ui.toast_phase = Phase::Pending,
        Phase::Leaving(_) | Phase::Hidden | Phase::Pending => {
            app.ui.toast_phase = Phase::Entering(app.anim_start());
            toast_frame(app);
        }
        _ => toast_frame(app),
    }
    schedule_toast_expiry(app);
}

/// Longest wait of a new toast for its images (decoding an icon takes a few ms).
const TOAST_IMAGE_WAIT: Duration = Duration::from_millis(50);

/// An image arrived: a toast waiting for its images shows once nothing is pending.
pub fn toast_image_done(app: &mut App) {
    if app.ui.toast_wait.is_some() && app.images.pending_count() == 0 {
        if let Some(t) = app.ui.toast_wait.take() {
            app.handle().remove(t);
        }
        app.ui.toast_waited = true;
        sync_toasts(app);
    }
}

fn toast_frame(app: &mut App) {
    let now = Instant::now();
    let t = app.theme;
    let phase = match app.ui.toast_phase {
        Phase::Hidden => return,
        Phase::Pending => Phase::Entering(now - osd::frame_interval(&t)),
        p => p,
    };
    let vis = osd::progress(&t, phase, now);
    let (x, y) = panel::toast_box(&t);
    let ids: Vec<String> = app.ui.toasts.iter().map(|t| t.id.clone()).collect();
    let drawn = app.present(&Role::Toast, |app, c, _, _| {
        let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
        panel::paint_toasts(c, &t, &items, x, y, vis).1
    });
    if !drawn {
        return;
    }
    app.ui.toast_phase = phase;
    if osd::settled(&t, phase, now) {
        if let Some(tk) = app.ui.toast_anim.take() {
            app.handle().remove(tk);
        }
        match phase {
            Phase::Entering(_) => app.ui.toast_phase = Phase::Shown,
            Phase::Leaving(_) => {
                app.ui.toast_phase = Phase::Hidden;
                app.unmap(&Role::Toast);
            }
            _ => {}
        }
    } else if app.ui.toast_anim.is_none() {
        app.ui.toast_anim = app
            .handle()
            .insert_source(Timer::from_duration(osd::frame_interval(&t)), |_, _, app: &mut App| {
                app.ui.toast_anim = None;
                toast_frame(app);
                TimeoutAction::Drop
            })
            .ok();
    }
}

fn schedule_toast_expiry(app: &mut App) {
    if let Some(t) = app.ui.toast_timer.take() {
        app.handle().remove(t);
    }
    if app.ui.toast_hover {
        return;
    }
    let Some(next) = app.ui.toasts.iter().filter_map(|t| t.until).min() else { return };
    let wait = next.saturating_duration_since(Instant::now());
    app.ui.toast_timer = app
        .handle()
        .insert_source(Timer::from_duration(wait), |_, _, app: &mut App| {
            app.ui.toast_timer = None;
            let now = Instant::now();
            app.ui.toasts.retain(|t| t.until.is_none_or(|u| u > now));
            sync_toasts(app);
            TimeoutAction::Drop
        })
        .ok();
}

fn remove_toast(app: &mut App, id: &str) {
    app.ui.toasts.retain(|t| t.id != id);
    sync_toasts(app);
}

// ---------------------------------------------------------------------------------------------
// Hooks

/// The active media player or its track changed: the card's media row follows.
pub fn media_changed(app: &mut App) {
    crate::frame::touch(app);
    crate::viz::sync(app);
    card::refresh(app);
}

/// The active player's position or volume moved (a tick a second while playing): the frame's
/// progress line and an open music page follow.
pub fn media_progress(app: &mut App) {
    crate::frame::touch(app);
    crate::palette::music_progress(app);
}

pub fn status_changed(app: &mut App) {
    crate::frame::touch(app);
    card::shadow::touch(app);
    card::refresh(app);
}

/// The window model changed (`structural`: monitors/workspaces re-queried).
pub fn hypr_changed(app: &mut App, structural: bool) {
    if structural {
        crate::corners::sync(app);
    }
    if card::is_open(app) {
        crate::overview::refresh(app);
        card::refresh(app);
    }
}

pub fn theme_changed(app: &mut App) {
    card::theme_changed(app);
    if !app.ui.toasts.is_empty() {
        sync_toasts(app);
    }
    crate::background::sync(app);
    crate::frame::theme_changed(app);
}

/// The compositor closed one of our surfaces.
pub fn closed(app: &mut App, role: &Role) {
    match role {
        Role::Card | Role::Catcher => card::surface_closed(app),
        Role::Toast => {
            app.ui.toasts.clear();
            app.ui.toast_phase = Phase::Hidden;
        }
        Role::Preview(n) => crate::capture::preview::closed(app, n),
        Role::Page(n) => crate::pages::close_request(app, n),
        _ => {}
    }
}

// ---------------------------------------------------------------------------------------------
// Input and activation

/// Runs an item's target. Returns whether something happened.
pub fn activate(app: &mut App, id: &str) -> Result<bool, String> {
    if app.core.items.get(id).is_some_and(|i| i.notif.is_some()) {
        crate::notify::invoke(app, id, "default")?;
        return Ok(true);
    }
    let Some(target) = app.core.items.get(id).and_then(|i| i.target.clone()) else { return Ok(false) };
    match target {
        Target::Window(addr) => {
            // `0x<id>`; window.focus flies there.
            let c = luneo_proto::Call { name: "window.focus".into(), params: json!({ "address": addr }) };
            actions::run(app, c, false, false, true).map_err(|e| e.message)?;
        }
        Target::Workspace(ws) => {
            // A monitor's view (B-199): its app gets the focus.
            let st = &app.core.wm;
            if let Some(w) = st.apps.iter().copied().find(|a| st.windows.iter().any(|w| w.id == *a && w.workspace as i64 == ws as i64)) {
                let c = luneo_proto::Call { name: "window.focus".into(), params: json!({ "address": crate::wmc::addr(w) }) };
                actions::run(app, c, false, false, true).map_err(|e| e.message)?;
            }
        }
        Target::Command(cmd) => exec(app, &crate::spawn::terminal_cmd(&cmd))?,
        Target::Run(name, params) => {
            actions::run(app, luneo_proto::Call { name, params }, false, false, true).map_err(|e| e.message)?;
        }
        Target::Open(path) => exec(app, &format!("xdg-open '{}'", path.replace('\'', "'\\''")))?,
        Target::Expand { .. } => return Ok(false),
    }
    Ok(true)
}

/// Starts a command through a shell, in its own scope
/// (`[desktop] app_scopes`).
pub fn exec(app: &App, cmd: &str) -> Result<(), String> {
    exec_app(app, cmd, None)
}

/// [`exec`] with the app's id for the scope name (desktop file id).
pub fn exec_app(app: &App, cmd: &str, id: Option<&str>) -> Result<(), String> {
    crate::spawn::guest_line_gate(std::iter::once(cmd))?;
    let cmd = &crate::spawn::scoped(cmd, id, app.core.config.desktop.app_scopes);
    // `&` detaches; the shell exits at once and is reaped here. The window may take the focus (an
    // xdg-activation token from luneod).
    crate::spawn::command("sh")
        .arg("-c")
        .arg(format!("{cmd} &"))
        .envs(crate::activation::launch_env())
        .stdin(std::process::Stdio::null())
        .status()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn activate_and_close(app: &mut App, id: &str) {
    // Details fold out in place: the card and the toast stay.
    if app.core.items.expand(id) {
        let shown = app.ui.toasts.iter().any(|t| t.id == id);
        items_changed(app, None);
        if shown {
            retime_toast(app, id, app.core.config.panel.toast_ms.max(15_000));
        }
        return;
    }
    match activate(app, id) {
        Ok(true) => {
            if app.core.items.get(id).is_some_and(|i| i.kind == Kind::Notice && i.notif.is_none()) {
                if app.core.config.notify.click == "open_remove" {
                    app.core.items.remove(id);
                } else {
                    app.core.items.set_opened(id);
                }
                items_changed(app, None);
            }
            card::close(app);
        }
        Ok(false) => {}
        Err(e) => eprintln!("luneod: item {id}: {e}"),
    }
}

pub fn dismiss(app: &mut App, id: &str) {
    if app.core.items.get(id).is_some_and(|i| i.dismissable) {
        app.core.items.remove(id);
        items_changed(app, None);
    }
}

/// A click on the card's feed (media, needs, notifications).
pub fn feed_hit(app: &mut App, h: Hit) {
    match h {
        Hit::Item(id) => {
            app.ui.sel = feed(app).iter().position(|i| i.id == id);
            activate_and_close(app, &id);
        }
        Hit::Dismiss(id) => dismiss(app, &id),
        Hit::Media(cmd) => {
            if let Err(e) = crate::media::command(app, cmd, false) {
                eprintln!("luneod: media: {e}");
            }
        }
        Hit::ClearAll => {
            crate::notify::note_clear_all(app);
            if app.core.items.clear() > 0 {
                items_changed(app, None);
            }
        }
        Hit::QuietFold => toggle_quiet(app),
        Hit::Summarize => {
            if let Err(e) = crate::notify::digest::summarize(app) {
                eprintln!("luneod: {e}");
            }
        }
        Hit::Action(id, key) => {
            if let Err(e) = crate::notify::invoke(app, &id, &key) {
                eprintln!("luneod: {e}");
            }
        }
        Hit::Reply(id) => start_reply(app, &id),
        Hit::Link(url) => {
            open_link(app, &url);
            card::close(app);
        }
        Hit::Menu(i) => {
            if let Some(m) = &mut app.ui.menu {
                m.sel = i;
            }
            run_menu(app);
        }
        Hit::Frame(_) | Hit::Workspace(_) | Hit::OvWin(_) | Hit::OvMin(_) | Hit::Agent(_) | Hit::AgentBtn(..) | Hit::Open | Hit::Power(_) | Hit::NewChat | Hit::AskField | Hit::ChatModels | Hit::ChatHistory | Hit::AiDeny | Hit::AiUndo | Hit::ChatChip(_) | Hit::ChatBig | Hit::Search | Hit::Mic | Hit::Row(_) | Hit::AiLine(_) | Hit::CapBar(_) | Hit::Preview | Hit::Quick(_) | Hit::QuickMenu(_) | Hit::Level(..) | Hit::MediaBar(..) => {}
        Hit::SetupNav(_) | Hit::SetupRow(_) | Hit::SetupToggle(_) | Hit::SetupMenu(_) | Hit::SetupMon(_) | Hit::SetupField(_) => {}
        Hit::ChatRow(..) | Hit::ChatInput | Hit::ChatVoice | Hit::ChatSuggest | Hit::ChatMedia(_) | Hit::ChatMsg(_) | Hit::ChatAttach(_) | Hit::ChatShrink(_) | Hit::ChatSendFiles | Hit::ChatEmoji | Hit::ChatFile | Hit::ChatEmojiCell(_) | Hit::ChatEmojiPanel | Hit::ChatPop(_) => crate::chats::click(app, &h),
        Hit::ViewerClose | Hit::ViewerPrev | Hit::ViewerNext | Hit::ViewerPlay | Hit::ViewerSeek => crate::chatview::click(app, &h),
        Hit::KeepYes | Hit::KeepRevert | Hit::PairYes | Hit::PairNo => {}
        Hit::ApproveYes | Hit::ApproveNo | Hit::ApproveLater | Hit::ApproveScope | Hit::ApproveRemember | Hit::AddrRow(_) | Hit::ClipText | Hit::ClipTool(_) | Hit::ClipCopy | Hit::ClipCancel => {}
    }
    card::refresh(app);
}

fn open_link(app: &mut App, url: &str) {
    let ok = ["http://", "https://", "mailto:", "file://"].iter().any(|p| url.starts_with(p));
    if !ok {
        eprintln!("luneod: link {url:?} not opened (scheme)");
        return;
    }
    if crate::browser::links::via_extension(app, url) {
        return;
    }
    if let Err(e) = exec(app, &format!("xdg-open {}", sh_quote(url))) {
        eprintln!("luneod: link: {e}");
    }
}

fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// Notification `id` takes an inline reply.
pub fn can_reply(app: &App, id: &str) -> bool {
    app.core.items.get(id).and_then(|i| i.notif.as_ref()).is_some_and(|n| n.reply.is_some())
}

/// Opens the inline reply field of notification `id` (keyboard mode, row selected).
pub fn start_reply(app: &mut App, id: &str) {
    if !can_reply(app, id) {
        return;
    }
    if !card::is_open(app) {
        palette::open(app, None);
    }
    if let Some(p) = app.ui.pal.open.as_mut() {
        p.area = palette::Area::Right;
    }
    app.ui.sel = feed(app).iter().position(|i| i.id == id);
    app.ui.menu = None;
    app.ui.reply = Some((id.to_string(), String::new()));
    card::refresh(app);
}

/// Opens the menu of the selected notification: Open, its actions, Reply, Mute app, Dismiss.
pub fn open_menu(app: &mut App, id: &str) {
    let Some(it) = app.core.items.get(id) else { return };
    let Some(n) = &it.notif else { return };
    let mut entries = vec![("Open".to_string(), MenuEntry::Open)];
    entries.extend(n.actions.iter().map(|a| (a.label.clone(), MenuEntry::Action(a.key.clone()))));
    if n.reply.is_some() {
        entries.push(("Reply".into(), MenuEntry::Reply));
    }
    if !n.app.is_empty() {
        let muted = crate::notify::rule_for(&app.core.config.notify.rule, &n.app, "").is_some_and(|r| r.mute);
        let label = if muted { format!("Unmute {}", n.app) } else { format!("Mute {}", n.app) };
        entries.push((label, MenuEntry::Mute(n.app.clone())));
    }
    entries.push(("Dismiss".into(), MenuEntry::Dismiss));
    app.ui.menu = Some(Menu { id: id.to_string(), entries, sel: 0 });
    card::refresh(app);
}

fn run_menu(app: &mut App) {
    let Some(m) = app.ui.menu.take() else { return };
    let Some((_, e)) = m.entries.get(m.sel).cloned() else { return };
    match e {
        MenuEntry::Open => activate_and_close(app, &m.id),
        MenuEntry::Action(key) => {
            if let Err(e) = crate::notify::invoke(app, &m.id, &key) {
                eprintln!("luneod: {e}");
            }
            card::refresh(app);
        }
        MenuEntry::Reply => start_reply(app, &m.id),
        MenuEntry::Mute(name) => {
            let muted = crate::notify::rule_for(&app.core.config.notify.rule, &name, "").is_some_and(|r| r.mute);
            let c = luneo_proto::Call { name: "notify.mute".into(), params: json!({ "app": name, "mute": !muted }) };
            if let Err(e) = actions::run(app, c, false, false, true) {
                eprintln!("luneod: mute: {}", e.message);
            }
            card::refresh(app);
        }
        MenuEntry::Dismiss => dismiss(app, &m.id),
    }
}

/// Dictated text into an open inline reply (appended). False: no reply is open.
pub fn dictate_reply(app: &mut App, text: &str) -> bool {
    let Some((id, t)) = app.ui.reply.clone() else { return false };
    let sep = if t.is_empty() || t.ends_with(char::is_whitespace) { "" } else { " " };
    app.ui.reply = Some((id, format!("{t}{sep}{}", text.trim())));
    card::refresh(app);
    true
}

/// Seconds a dictated notification reply waits before it is sent.
const REPLY_SEND_S: u8 = 2;

/// Starts the countdown that sends an open notification reply holding text (after a dictation).
/// False: no such reply is open.
pub fn reply_send_soon(app: &mut App) -> bool {
    if !app.ui.reply.as_ref().is_some_and(|r| !r.1.trim().is_empty()) {
        return false;
    }
    stop_reply_send(app);
    let t = Timer::from_duration(Duration::from_secs(1));
    let Ok(tok) = app.handle().insert_source(t, |_, _, app| {
        let left = app.ui.reply_send.as_ref().map_or(0, |r| r.0.saturating_sub(1));
        if left > 0 {
            if let Some(r) = app.ui.reply_send.as_mut() {
                r.0 = left;
            }
            card::refresh(app);
            return TimeoutAction::ToDuration(Duration::from_secs(1));
        }
        app.ui.reply_send = None;
        // Only while the panel still shows it (closing the panel stops the countdown).
        if !card::is_open(app) {
            return TimeoutAction::Drop;
        }
        if let Some((id, text)) = app.ui.reply.take().filter(|r| !r.1.trim().is_empty()) {
            if let Err(e) = crate::notify::reply(app, &id, &text) {
                eprintln!("luneod: reply: {e}");
            }
        }
        card::refresh(app);
        TimeoutAction::Drop
    }) else {
        return false;
    };
    app.ui.reply_send = Some((REPLY_SEND_S, tok));
    card::refresh(app);
    true
}

/// Stops a running reply countdown (the reply stays open).
fn stop_reply_send(app: &mut App) {
    if let Some((_, tok)) = app.ui.reply_send.take() {
        app.handle().remove(tok);
    }
}

/// Keys while a reply is typed. True: handled. Any key stops a countdown first.
pub fn reply_key(app: &mut App, k: &KeyIn) -> bool {
    let Some((id, text)) = app.ui.reply.clone() else { return false };
    if app.ui.reply_send.is_some() {
        stop_reply_send(app);
        if k.sym != Keysym::Escape {
            card::refresh(app);
            return true;
        }
    }
    match k.sym {
        Keysym::Escape => app.ui.reply = None,
        // Shift+Enter is a new line everywhere in luneo (KC 2026-12-11).
        Keysym::Return | Keysym::KP_Enter if k.shift => app.ui.reply = Some((id, text + "\n")),
        Keysym::Return | Keysym::KP_Enter if !text.trim().is_empty() => {
            app.ui.reply = None;
            if let Err(e) = crate::notify::reply(app, &id, &text) {
                eprintln!("luneod: reply: {e}");
            }
        }
        Keysym::BackSpace => {
            let mut t = text;
            if k.ctrl {
                t.clear();
            } else {
                t.pop();
            }
            app.ui.reply = Some((id, t));
        }
        Keysym::v | Keysym::V if k.ctrl => crate::clipboard::read_text(app, move |app, p| {
            if let Some(r) = app.ui.reply.as_mut().filter(|r| r.0 == id) {
                r.1.push_str(&p);
                card::refresh(app);
            }
        }),
        _ => {
            let typed: String = k.text.as_deref().unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if typed.is_empty() || k.ctrl || k.alt {
                return true;
            }
            app.ui.reply = Some((id, text + &typed));
        }
    }
    card::refresh(app);
    true
}

/// Keys while a notification menu is open. True: handled.
pub fn menu_key(app: &mut App, k: &KeyIn) -> bool {
    let Some(m) = &mut app.ui.menu else { return false };
    let n = m.entries.len();
    match k.sym {
        Keysym::Escape | Keysym::Tab | Keysym::ISO_Left_Tab | Keysym::Left => app.ui.menu = None,
        Keysym::Down => m.sel = (m.sel + 1) % n,
        Keysym::Up => m.sel = (m.sel + n - 1) % n,
        Keysym::Return | Keysym::KP_Enter => {
            run_menu(app);
            return true;
        }
        _ => return true,
    }
    card::refresh(app);
    true
}

pub fn input(app: &mut App, ev: Input) {
    if crate::saver::input(app, &ev) {
        return;
    }
    if crate::filechooser::input(app, &ev) {
        return;
    }
    if crate::capture::input(app, &ev) {
        return;
    }
    if crate::clipedit::input(app, &ev) {
        return;
    }
    if crate::appinfo::note::input(app, &ev) {
        return;
    }
    if crate::pip::input(app, &ev) {
        return;
    }
    if crate::frame::input(app, &ev) {
        return;
    }
    if crate::card::shadow::input(app, &ev) {
        return;
    }
    // A luneo app's events run the card's handlers with the page as their host.
    if crate::pages::hosting(app).is_none()
        && let Some(mode) = crate::pages::event_page(app, &ev)
    {
        if matches!(ev, Input::Click(..) | Input::RightClick(..)) {
            app.ui.pages.press = Some(mode);
        }
        let ev = crate::pages::as_card(ev);
        crate::pages::with(app, mode, |app| input(app, ev));
        return;
    }
    match ev {
        Input::Enter(r @ Role::Corner(..)) => crate::corners::enter(app, r),
        Input::Leave(ref r @ Role::Corner(..)) => crate::corners::leave(app, &r.clone()),
        Input::Motion(Role::Corner(..), ..) | Input::Click(Role::Corner(..), ..) | Input::Release(Role::Corner(..), ..) | Input::Scroll(Role::Corner(..), _) => {}
        Input::Enter(Role::Toast) => {
            app.ui.toast_hover = true;
            if let Some(t) = app.ui.toast_timer.take() {
                app.handle().remove(t);
            }
        }
        Input::Leave(Role::Toast) => {
            app.ui.toast_hover = false;
            let min = Instant::now() + TOAST_AFTER_HOVER;
            for t in &mut app.ui.toasts {
                if let Some(u) = &mut t.until {
                    *u = (*u).max(min);
                }
            }
            schedule_toast_expiry(app);
        }
        Input::Click(Role::Catcher, ..) => card::close(app),
        Input::Click(Role::Card, x, y) => card::click(app, x, y),
        Input::RightClick(Role::Card, x, y) => card::right_click(app, x, y),
        Input::Motion(Role::Card, x, y) if crate::setup::dragging(app) => {
            crate::setup::drag_motion(app, x, y);
            card::refresh_soon(app);
        }
        Input::Release(_, x, y) if crate::setup::dragging(app) => {
            crate::setup::drag_end(app, x, y);
            card::refresh(app);
        }
        Input::Motion(Role::Card, x, y) if crate::overview::dragging(app) => {
            crate::overview::drag_motion(app, x, y);
            card::refresh_soon(app);
        }
        Input::Release(_, x, y) if crate::overview::dragging(app) => {
            crate::overview::drag_end(app, x, y);
            if card::is_open(app) {
                card::refresh(app);
            }
        }
        Input::Motion(Role::Card, x, _) if crate::palette::level_dragging(app) => {
            crate::palette::level_drag_motion(app, x);
            card::refresh_soon(app);
        }
        Input::Release(..) if crate::palette::level_dragging(app) => crate::palette::level_drag_end(app),
        Input::Motion(Role::Card, x, y) if crate::chats::pressing(app) => crate::chats::press_motion(app, x, y),
        Input::Release(_, x, y) if crate::chats::pressing(app) => crate::chats::press_release(app, x, y),
        Input::Motion(Role::Card, x, y) => card::hover(app, x, y),
        Input::Leave(Role::Card) => card::hover(app, -1.0, -1.0),
        Input::Scroll(Role::Card, dy) => card::scroll(app, dy),
        Input::Key(ref k) if crate::approve::open(app) => crate::approve::key(app, k),
        Input::Click(ref r @ Role::Approve(_), x, y) => crate::approve::click(app, &r.clone(), x, y),
        Input::Release(Role::Approve(_), ..) => crate::approve::pointer_up(app),
        Input::Leave(Role::Approve(_)) | Input::Enter(Role::Approve(_)) | Input::Motion(Role::Approve(_), ..) | Input::Scroll(Role::Approve(_), _) => {}
        Input::Key(ref k) if crate::browser::addr::is_open(app) => crate::browser::addr::key(app, k),
        Input::Click(ref r @ (Role::BrowserAddr(_) | Role::AddrCatcher(_)), x, y) => crate::browser::addr::click(app, &r.clone(), x, y),
        Input::Leave(Role::BrowserAddr(_) | Role::AddrCatcher(_))
        | Input::Enter(Role::BrowserAddr(_) | Role::AddrCatcher(_))
        | Input::Motion(Role::BrowserAddr(_) | Role::AddrCatcher(_), ..)
        | Input::Release(Role::BrowserAddr(_) | Role::AddrCatcher(_), ..)
        | Input::Scroll(Role::BrowserAddr(_) | Role::AddrCatcher(_), _) => {}
        Input::Key(ref k) if crate::bluetooth::prompt_active(app) => {
            crate::bluetooth::prompt_key(app, k);
        }
        Input::Click(ref r @ Role::BtPrompt(_), x, y) => crate::bluetooth::prompt_click(app, &r.clone(), x, y),
        Input::Enter(Role::BtPrompt(_)) | Input::Leave(Role::BtPrompt(_)) | Input::Motion(Role::BtPrompt(_), ..) | Input::Release(Role::BtPrompt(_), ..) | Input::Scroll(Role::BtPrompt(_), _) => {}
        Input::Key(ref k) if crate::monitors::keep_active(app) => {
            crate::monitors::keep_key(app, k);
        }
        Input::Click(ref r @ Role::Keep(_), x, y) => crate::monitors::keep_click(app, &r.clone(), x, y),
        Input::Enter(Role::Keep(_)) | Input::Leave(Role::Keep(_)) | Input::Motion(Role::Keep(_), ..) | Input::Release(Role::Keep(_), ..) | Input::Scroll(Role::Keep(_), _) => {}
        Input::Key(k) if card::is_open(app) => card::key(app, k),
        Input::Click(Role::Toast, x, y) => {
            let h = app.hits(&Role::Toast).and_then(|h| h.at(x, y)).cloned();
            match h {
                Some(Hit::Dismiss(id)) => remove_toast(app, &id),
                Some(Hit::Item(id)) => {
                    match activate(app, &id) {
                        Ok(true) => {
                            if app.core.items.get(&id).is_some_and(|i| i.kind == Kind::Notice && i.notif.is_none()) {
                                if app.core.config.notify.click == "open_remove" {
                                    app.core.items.remove(&id);
                                } else {
                                    app.core.items.set_opened(&id);
                                }
                            }
                        }
                        Ok(false) => {}
                        Err(e) => eprintln!("luneod: item {id}: {e}"),
                    }
                    remove_toast(app, &id);
                    items_changed(app, None);
                }
                Some(Hit::Action(id, key)) => {
                    if let Err(e) = crate::notify::invoke(app, &id, &key) {
                        eprintln!("luneod: {e}");
                    }
                    remove_toast(app, &id);
                }
                Some(Hit::Reply(id)) => start_reply(app, &id),
                Some(Hit::Link(url)) => open_link(app, &url),
                _ => {}
            }
        }
        _ => {}
    }
}

/// Renders the card (each mode), toasts and the media OSD offscreen as
/// PAM files into `dir` (visual checks while the screen is off). Returns the file names.
pub fn snapshot(app: &mut App, dir: &std::path::Path, scale: f32, query: &str) -> Result<Vec<String>, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let t = app.theme;
    let name = t.name.as_str();
    let mut files = Vec::new();
    let mut save = |file: String, (w, h, px): (u32, u32, Vec<u8>)| -> Result<(), String> {
        let path = dir.join(&file);
        let mut data = format!("P7\nWIDTH {w}\nHEIGHT {h}\nDEPTH 4\nMAXVAL 255\nTUPLTYPE RGB_ALPHA\nENDHDR\n").into_bytes();
        data.extend_from_slice(&px);
        std::fs::write(&path, data).map_err(|e| format!("{}: {e}", path.display()))?;
        files.push(file);
        Ok(())
    };
    for (file, px) in card::snapshot(app, scale, query)? {
        save(file, px)?;
    }
    let ids: Vec<String> = app.core.items.sorted().iter().take(3).map(|i| i.id.clone()).collect();
    if !ids.is_empty() {
        let (x, y) = panel::toast_box(&t);
        let h = app.measure(scale, |app, c| {
            let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
            panel::paint_toasts(c, &t, &items, x, y, 1.0).0
        });
        let px = app.snapshot_with(panel::column_surface_w(&t) as f32, y + h + 40.0, scale, |app, c| {
            let items: Vec<_> = ids.iter().filter_map(|id| app.core.items.get(id)).collect();
            panel::paint_toasts(c, &t, &items, x, y, 1.0);
        })?;
        save(format!("toast-{name}.pam"), px)?;
    }
    let px = crate::saver::snapshot(app, 1280.0, 800.0, scale, 20.0)?;
    save(format!("saver-{name}.pam"), px)?;
    if crate::media::view(app).is_some() {
        let st = crate::osd::OsdState { kind: crate::osd::OsdKind::Media, value: 0, muted: false };
        let (w, h, px) = app.snapshot_osd(st, scale)?;
        save(format!("osd-media-{name}.pam"), (w, h, px))?;
    }
    Ok(files)
}

/// Item ids of the toasts on screen.
pub fn toast_ids(app: &App) -> Vec<String> {
    app.ui.toasts.iter().map(|t| t.id.clone()).collect()
}

/// State for `introspect`.
pub fn state(app: &App) -> serde_json::Value {
    json!({
        "panel": card::state(app),
        "pages": crate::pages::state(app),
        "dual": crate::dualview::state(app),
        "tabdrag": crate::tabdrag::state(app),
        "clipcard": crate::clipcard::state(app),
        "clipedit": crate::clipedit::state(app),
        "browser": crate::browser::state(app),
        "search": palette::state(app),
        "overview": crate::overview::state(app),
        "toasts": app.ui.toasts.iter().map(|t| &t.id).collect::<Vec<_>>(),
        "approve": crate::approve::state(app),
    })
}
