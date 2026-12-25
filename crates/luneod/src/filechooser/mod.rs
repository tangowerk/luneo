//! luneo's own file chooser (B-173, SPEC 2026-12-16 "Eigener Datei-Dialog"): the portal's
//! FileChooser (OpenFile, SaveFile, SaveFiles) answered by a dialog of luneo's own, a layer surface
//! over the asking window that holds the keyboard until it is answered.
//!
//! - capture/portal.rs takes the D-Bus calls (only from xdg-desktop-portal) and hands them here;
//!   the reply waits in the request until the user picks, cancels, or the app closes the request.
//! - One dialog at a time; later requests wait in a queue.
//! - The model (listing, filters, names, URIs) is in `model.rs`, drawing and keys in `view.rs`,
//!   the preview in `preview.rs`, Recent and the last folder per app in `recent.rs`.
//! - Typing three characters also searches the file search's roots (B-126, `files::walk`): the
//!   hits follow the folder's own under "Everywhere".

pub mod model;
mod preview;
pub(crate) mod recent;
mod view;

use std::collections::{BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use dbus::Message;
use dbus::arg::{PropMap, RefArg};
use serde_json::json;

use crate::app::{App, KeyIn, Role};
use crate::surface::{SILENT, Surface};
use crate::textedit::Field;
use model::{Entry, Filter};

/// Response codes: success, cancelled by the user, ended another way.
const OK: u32 = 0;
const CANCELLED: u32 = 1;
const OTHER: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Kind {
    Open,
    Save,
    SaveFiles,
}

/// An extra option of the app: a choice of `options`, or a check box when it has none
/// (value "true"/"false").
#[derive(Clone, Debug, PartialEq)]
pub struct Choice {
    pub id: String,
    pub label: String,
    pub options: Vec<(String, String)>,
    pub value: String,
}

/// One request as the portal sent it.
pub struct Req {
    /// The prepared method return (sent with the answer).
    ret: Option<Message>,
    pub handle: String,
    pub kind: Kind,
    pub app_id: String,
    pub parent: String,
    pub title: String,
    pub accept: String,
    pub multiple: bool,
    pub directory: bool,
    pub filters: Vec<Filter>,
    pub filter: Option<usize>,
    pub choices: Vec<Choice>,
    pub name: String,
    pub folder: Option<PathBuf>,
    pub file: Option<PathBuf>,
    pub files: Vec<PathBuf>,
    /// Asked by luneo itself ([`ask`]): gets the chosen paths (none: cancelled) instead of a D-Bus answer.
    pub done: Option<Done>,
}

/// What luneo's own caller does with the answer.
pub type Done = Box<dyn FnOnce(&mut App, Vec<PathBuf>)>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Focus {
    List,
    Name,
}

/// A place on the left: an open app's project folder, Home, a bookmark, a drive.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub label: String,
    pub path: PathBuf,
    pub glyph: &'static str,
    /// An open app's project folder (Alt+1–9 pick them).
    pub workspace: bool,
    /// Recent (no folder of its own).
    pub recent: bool,
    /// The heading above it, for the first place of a block.
    pub block: Option<&'static str>,
}

/// The open dialog.
pub struct Dlg {
    pub req: Req,
    pub out: String,
    /// Logical size and top-left on the output.
    pub size: (f32, f32),
    pub at: (f32, f32),
    pub dir: PathBuf,
    /// Recent is shown instead of `dir` (which stays where Backspace returns to).
    pub recent: bool,
    /// The listing (`all[..local]`), then the file search's hits for the typed text.
    pub all: Vec<Entry>,
    pub local: usize,
    /// Indices into `all` as shown (hidden files and the typed text applied): the listing's first
    /// (`shown[..nlocal]`), then the search hits.
    pub shown: Vec<usize>,
    pub nlocal: usize,
    pub sel: usize,
    pub top: usize,
    /// Marked entries (full paths).
    pub marks: BTreeSet<PathBuf>,
    pub hidden: bool,
    /// Typed text: filters the folder, or a path (`~…`, `/…`) to jump to.
    pub q: String,
    pub focus: Focus,
    pub name: Field,
    /// Overwrite question: the paths that exist, and which button is selected (0 cancel).
    pub ask: Option<(Vec<PathBuf>, usize)>,
    pub places: Vec<Place>,
    /// Why the folder can't be shown.
    pub err: Option<String>,
    /// Hit areas of the last frame (view.rs).
    pub hits: Vec<(view::Hit, [f32; 4])>,
    pub pv: Option<preview::Preview>,
    /// The agent whose input the dialog took last (its pill shows in the head); None after the
    /// user's own input.
    pub agent: Option<String>,
}

#[derive(Default)]
pub struct State {
    pub open: Option<Dlg>,
    queue: VecDeque<Req>,
    /// Answers given (introspection).
    answered: u64,
    /// Generation of the file search (a newer query stops an older walk).
    find: Arc<AtomicU64>,
}

// ---------------------------------------------------------------------------------------------
// D-Bus arguments

fn items(a: &dyn RefArg) -> Vec<&dyn RefArg> {
    a.as_iter().map(|i| i.collect()).unwrap_or_default()
}

/// A variant's content (variants nest: `v` holding the value).
fn inner(a: &dyn RefArg) -> &dyn RefArg {
    if a.signature().starts_with('v') { items(a).into_iter().next().unwrap_or(a) } else { a }
}

fn bytes(a: &dyn RefArg) -> Vec<u8> {
    items(inner(a)).iter().filter_map(|b| b.as_u64()).map(|b| b as u8).collect()
}

fn opt<'a>(o: &'a PropMap, k: &str) -> Option<&'a dyn RefArg> {
    o.get(k).map(|v| inner(&*v.0))
}

fn opt_str(o: &PropMap, k: &str) -> Option<String> {
    opt(o, k).and_then(|a| a.as_str()).map(str::to_string)
}

fn opt_bool(o: &PropMap, k: &str) -> bool {
    opt(o, k).and_then(|a| a.as_u64()).is_some_and(|b| b != 0)
}

/// `(sa(us))`: a filter.
fn filter_of(a: &dyn RefArg) -> Option<Filter> {
    let f = items(a);
    let name = f.first()?.as_str()?.trim().to_string();
    let raw = items(*f.get(1)?)
        .into_iter()
        .filter_map(|p| {
            let p = items(p);
            Some((p.first()?.as_u64()? as u32, p.get(1)?.as_str()?.to_string()))
        })
        .collect();
    Some(Filter::new(name, raw))
}

/// `a(ssa(ss)s)`: the app's choices.
fn choices_of(a: &dyn RefArg) -> Vec<Choice> {
    items(a)
        .into_iter()
        .filter_map(|c| {
            let c = items(c);
            let options: Vec<(String, String)> = items(*c.get(2)?)
                .into_iter()
                .filter_map(|o| {
                    let o = items(o);
                    Some((o.first()?.as_str()?.to_string(), o.get(1)?.as_str()?.to_string()))
                })
                .collect();
            let def = c.get(3).and_then(|d| d.as_str()).unwrap_or("").to_string();
            let value = match () {
                _ if options.is_empty() => if def == "true" { "true".into() } else { "false".into() },
                _ if options.iter().any(|(id, _)| *id == def) => def,
                _ => options[0].0.clone(),
            };
            Some(Choice { id: c.first()?.as_str()?.to_string(), label: c.get(1)?.as_str()?.to_string(), options, value })
        })
        .collect()
}

fn parse(m: &Message, kind: Kind) -> Result<Req, String> {
    let (handle, app_id, parent, title, o): (dbus::Path, String, String, String, PropMap) =
        m.read5().map_err(|e| e.to_string())?;
    let filters: Vec<Filter> = opt(&o, "filters").map(|a| items(a).into_iter().filter_map(filter_of).collect()).unwrap_or_default();
    let current = opt(&o, "current_filter").and_then(filter_of);
    // The current filter is one of the list, or the only one when the app gave none.
    let (filters, filter) = match current {
        Some(c) => match filters.iter().position(|f| f.raw == c.raw) {
            Some(i) => (filters, Some(i)),
            None if filters.is_empty() => (vec![c], Some(0)),
            None => (filters, Some(0)),
        },
        None => {
            let i = (!filters.is_empty()).then_some(0);
            (filters, i)
        }
    };
    let files = opt(&o, "files").map(|a| items(a).into_iter().filter_map(|f| model::path_of(&bytes(f))).collect()).unwrap_or_default();
    Ok(Req {
        ret: Some(m.method_return()),
        handle: handle.to_string(),
        kind,
        app_id,
        parent,
        title,
        accept: opt_str(&o, "accept_label").unwrap_or_default().replace('_', ""),
        multiple: kind == Kind::Open && opt_bool(&o, "multiple"),
        directory: kind == Kind::SaveFiles || (kind == Kind::Open && opt_bool(&o, "directory")),
        filters,
        filter,
        choices: opt(&o, "choices").map(choices_of).unwrap_or_default(),
        name: opt_str(&o, "current_name").unwrap_or_default(),
        folder: opt(&o, "current_folder").and_then(|a| model::path_of(&bytes(a))),
        file: opt(&o, "current_file").and_then(|a| model::path_of(&bytes(a))),
        files,
        done: None,
    })
}

// ---------------------------------------------------------------------------------------------
// Requests

/// OpenFile / SaveFile / SaveFiles from the portal. None: the answer comes later.
pub fn request(app: &mut App, m: &Message, kind: Kind) -> Result<Option<Message>, String> {
    let req = parse(m, kind)?;
    if crate::lock::is_locked(app) {
        let mut req = req;
        let ret = req.ret.take().expect("fresh request");
        app.ui.fc.answered += 1;
        return Ok(Some(ret.append2(OTHER, PropMap::new())));
    }
    app.ui.fc.queue.push_back(req);
    if app.ui.fc.open.is_none() {
        next(app);
    }
    Ok(None)
}

/// luneo's own file question (the chats' attach button): files to open, `done` gets the chosen paths
/// (empty when cancelled). `app_id` names the asker (its last folder is a place and the start).
pub fn ask(app: &mut App, title: &str, app_id: &str, multiple: bool, done: Done) {
    if crate::lock::is_locked(app) {
        return done(app, Vec::new());
    }
    let req = Req {
        ret: None,
        handle: String::new(),
        kind: Kind::Open,
        app_id: app_id.into(),
        parent: String::new(),
        title: title.into(),
        accept: String::new(),
        multiple,
        directory: false,
        filters: Vec::new(),
        filter: None,
        choices: Vec::new(),
        name: String::new(),
        folder: recent::last_folder(app_id),
        file: None,
        files: Vec::new(),
        done: Some(done),
    };
    app.ui.fc.queue.push_back(req);
    if app.ui.fc.open.is_none() {
        next(app);
    }
}

/// The app gave up (Request.Close): its dialog closes without an answer.
pub fn closed(app: &mut App, handle: &str) -> bool {
    let st = &mut app.ui.fc;
    if let Some(i) = st.queue.iter().position(|r| r.handle == handle) {
        st.queue.remove(i);
        return true;
    }
    if st.open.as_ref().is_some_and(|d| d.req.handle == handle) {
        take(app);
        next(app);
        return true;
    }
    false
}

/// The portal frontend went away: everything ends unanswered.
pub fn frontend_gone(app: &mut App) {
    // luneo's own questions stay.
    app.ui.fc.queue.retain(|r| r.done.is_some());
    if app.ui.fc.open.as_ref().is_some_and(|d| d.req.done.is_none()) {
        take(app);
        next(app);
    }
}

/// Opens the next queued request.
fn next(app: &mut App) {
    let Some(req) = app.ui.fc.queue.pop_front() else { return };
    let Some((out, size, at)) = place(app, &req.parent) else {
        eprintln!("luneod: file chooser: no output to show it on");
        return finish(app, req, OTHER, PropMap::new());
    };
    let start = start_dir(app, &req);
    // Unsandboxed apps come without an app id: the asking window's class names them.
    let mut req = req;
    if req.app_id.is_empty()
        && let Some(c) = parent_window(app, &req.parent).and_then(|a| crate::capture::wmlayout::client(app, &a))
    {
        req.app_id = c.class;
    }
    let mut name = Field::new(&match (&req.file, req.kind) {
        (Some(f), Kind::Save) => f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
        _ => req.name.clone(),
    });
    // The name without its extension is selected: typing replaces it, the type stays.
    name.anchor = 0;
    name.cur = model::split_ext(&name.text).0.len();
    let focus = if req.kind == Kind::Save { Focus::Name } else { Focus::List };
    let places = places(app, &req.app_id);
    let d = Dlg {
        req,
        out,
        size,
        at,
        dir: start.clone(),
        recent: false,
        all: Vec::new(),
        local: 0,
        shown: Vec::new(),
        nlocal: 0,
        sel: 0,
        top: 0,
        marks: BTreeSet::new(),
        hidden: false,
        q: String::new(),
        focus,
        name,
        ask: None,
        places,
        err: None,
        hits: Vec::new(),
        pv: None,
        agent: None,
    };
    app.ui.fc.open = Some(d);
    go(app, start, None);
    view::show(app);
}

/// Where the dialog goes: over the asking window (the focused one when the portal names none
/// luneo knows), centred, inside its output. Output name, size, top-left on the output.
fn place(app: &App, parent: &str) -> Option<(String, (f32, f32), (f32, f32))> {
    let outs = crate::capture::user_outputs(app);
    let win = parent_window(app, parent).and_then(|a| crate::capture::wmlayout::client(app, &a)).filter(|c| !c.hidden);
    let out = win
        .as_ref()
        .and_then(|c| outs.iter().find(|o| o.name == c.output))
        .or_else(|| crate::wmc::active_output(app).and_then(|n| outs.iter().find(|o| o.name == n)))
        .or(outs.first())?;
    let (ow, oh) = (out.w as f32, out.h as f32);
    let size = (view::W.min(ow - 24.0).max(320.0), view::H.min(oh - 24.0).max(240.0));
    // The centre of the window's part on this output (or of the output).
    let (cx, cy) = match &win {
        Some(c) => {
            let x0 = (c.at.0 as f64).max(out.x);
            let y0 = (c.at.1 as f64).max(out.y);
            let x1 = ((c.at.0 + c.size.0) as f64).min(out.x + out.w);
            let y1 = ((c.at.1 + c.size.1) as f64).min(out.y + out.h);
            if x1 > x0 && y1 > y0 { (((x0 + x1) / 2.0 - out.x) as f32, ((y0 + y1) / 2.0 - out.y) as f32) } else { (ow / 2.0, oh / 2.0) }
        }
        None => (ow / 2.0, oh / 2.0),
    };
    let x = (cx - size.0 / 2.0).clamp(0.0, (ow - size.0).max(0.0));
    let y = (cy - size.1 / 2.0).clamp(0.0, (oh - size.1).max(0.0));
    Some((out.name.clone(), size, (x.round(), y.round())))
}

/// The asking window's address: the one the portal's `parent_window` names (luneo-wm reports
/// xdg-foreign exports and X ids, luneo_wm_v1 v16), else the focused window.
fn parent_window(app: &App, parent: &str) -> Option<String> {
    crate::wmc::window_of_handle(app, parent)
        .map(crate::wmc::addr)
        .or_else(|| crate::capture::wmlayout::active_window(app))
}

/// The folder to start in: the app's, the current file's, else the asking window's workspace
/// folder, else Home.
fn start_dir(app: &App, req: &Req) -> PathBuf {
    let home = crate::folders::expand(crate::folders::HOME);
    if let Some(f) = req.folder.as_ref().filter(|f| f.is_dir()) {
        return f.clone();
    }
    if let Some(f) = req.file.as_ref().and_then(|f| f.parent()).filter(|f| f.is_dir()) {
        return f.to_path_buf();
    }
    let ws = crate::capture::wmlayout::active_window(app)
        .and_then(|a| a.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()))
        .and_then(|id| app.core.wm.windows.iter().find(|w| w.id == id))
        .and_then(|w| app.core.wm.workspaces.iter().find(|i| i.id == w.workspace))
        .filter(|i| crate::folders::is_dir(&i.name))
        .map(|i| crate::folders::expand(&i.name))
        .filter(|p| p.is_dir());
    ws.unwrap_or(home)
}

/// Workspaces with a folder, Home, Recent, the asking app's last folder, the usual folders, GTK
/// bookmarks, the root.
fn places(app: &App, app_id: &str) -> Vec<Place> {
    let home = crate::folders::expand(crate::folders::HOME);
    let mut v: Vec<Place> = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let mut push = |v: &mut Vec<Place>, label: String, path: PathBuf, glyph: &'static str, workspace: bool| {
        if seen.contains(&path) || !path.is_dir() {
            return;
        }
        seen.push(path.clone());
        v.push(Place { label, path, glyph, workspace, recent: false, block: None });
    };
    // The project folders open apps work in (B-199: terminals by their identity).
    let dirs: Vec<String> = app
        .core
        .wm
        .apps
        .iter()
        .filter_map(|id| crate::frame::told_key(app, *id)?.strip_prefix("dir:").map(str::to_string))
        .filter(|d| crate::folders::is_dir(d) && d != crate::folders::HOME)
        .collect();
    for d in dirs {
        push(&mut v, crate::folders::label(&d), crate::folders::expand(&d), "◆", true);
    }
    let n = v.len();
    push(&mut v, "Home".into(), home.clone(), "⌂", false);
    v.push(Place { label: "Recent".into(), path: PathBuf::new(), glyph: "↺", workspace: false, recent: true, block: None });
    if let Some(p) = recent::last_folder(app_id) {
        let who = app_id.rsplit('.').next().unwrap_or(app_id);
        let who: String = who.chars().take(1).flat_map(char::to_uppercase).chain(who.chars().skip(1)).collect();
        v.push(Place { label: format!("Last in {who}"), path: p, glyph: "»", workspace: false, recent: false, block: None });
    }
    for d in ["Desktop", "Documents", "Downloads", "Pictures", "Videos", "Music"] {
        push(&mut v, d.into(), home.join(d), "▸", false);
    }
    for (path, label) in bookmarks(&home) {
        push(&mut v, label, path, "★", false);
    }
    push(&mut v, "Root".into(), PathBuf::from("/"), "/", false);
    if n > 0 {
        v[0].block = Some("Projects");
    }
    if let Some(p) = v.get_mut(n) {
        p.block = Some("Places");
    }
    v
}

/// GTK's bookmarks (`~/.config/gtk-3.0/bookmarks`: `file:///path label`).
fn bookmarks(home: &Path) -> Vec<(PathBuf, String)> {
    let Ok(t) = std::fs::read_to_string(home.join(".config/gtk-3.0/bookmarks")) else { return Vec::new() };
    t.lines()
        .filter_map(|l| {
            let (u, label) = l.split_once(' ').map_or((l, None), |(u, n)| (u, Some(n.trim())));
            let p = PathBuf::from(unescape(u.strip_prefix("file://")?));
            let label = label.filter(|n| !n.is_empty()).map(str::to_string).or_else(|| p.file_name().map(|n| n.to_string_lossy().into_owned()))?;
            Some((p, label))
        })
        .collect()
}

/// Undoes percent-encoding (`%20`).
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Some(v) = std::str::from_utf8(&b[i + 1..i + 3]).ok().and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// ---------------------------------------------------------------------------------------------
// Navigation

/// Shows `dir` (selecting `select` when it is there).
fn go(app: &mut App, dir: PathBuf, select: Option<String>) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    // One spelling per folder ("~" expands with a trailing slash).
    let dir: PathBuf = dir.components().collect();
    match model::list(&dir) {
        Ok(all) => {
            d.all = all;
            d.err = None;
        }
        Err(e) => {
            d.all = Vec::new();
            d.err = Some(e.to_string());
        }
    }
    d.dir = dir;
    d.recent = false;
    d.local = d.all.len();
    d.q.clear();
    d.marks.clear();
    refilter(d);
    if let Some(n) = select
        && let Some(k) = d.shown.iter().position(|&i| d.all[i].name == n)
    {
        d.sel = k;
    }
    keep_in_view(d);
}

/// Shows Recent (Backspace goes back to the folder).
pub(crate) fn open_recent(app: &mut App) {
    if app.ui.search.frecency.is_none() {
        app.ui.search.frecency = Some(crate::frecency::Frecency::open(crate::frecency::default_path()));
    }
    let all = recent::list(app.ui.search.frecency.as_ref());
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    d.all = all;
    d.local = d.all.len();
    d.err = None;
    d.recent = true;
    d.q.clear();
    d.marks.clear();
    refilter(d);
}

/// The full path of an entry.
pub fn full(d: &Dlg, e: &Entry) -> PathBuf {
    e.at.clone().unwrap_or_else(|| d.dir.join(&e.name))
}

/// The typed text changed: the listing filtered again, the file search asked.
pub(crate) fn typed(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    refilter(d);
    find(app);
}

/// The shown entries again (hidden files, the typed text); the search's hits go.
fn refilter(d: &mut Dlg) {
    d.all.truncate(d.local);
    let q = if d.q.starts_with(['~', '/']) { String::new() } else { d.q.to_lowercase() };
    d.shown = d
        .all
        .iter()
        .enumerate()
        .filter(|(_, e)| d.hidden || !e.hidden() || (!q.is_empty() && q.starts_with('.')))
        .filter(|(_, e)| q.is_empty() || e.name.to_lowercase().contains(&q))
        .map(|(i, _)| i)
        .collect();
    // Typing: the best match first (name starting with the text), folders kept first.
    if !q.is_empty() {
        let all = &d.all;
        d.shown.sort_by_key(|&i| (!all[i].dir, !all[i].name.to_lowercase().starts_with(&q)));
    }
    d.nlocal = d.shown.len();
    d.sel = 0;
    d.top = 0;
}

/// Hits from elsewhere shown at most.
const FOUND: usize = 8;

/// From three typed characters on: the file search over its roots, hits outside this folder
/// appended to the listing.
fn find(app: &mut App) {
    let g = app.ui.fc.find.fetch_add(1, Ordering::SeqCst) + 1;
    let Some(d) = app.ui.fc.open.as_ref() else { return };
    let q = d.q.trim().to_string();
    let cfg = &app.core.config.files;
    if q.chars().count() < 3 || q.starts_with(['~', '/']) || !cfg.enabled {
        return;
    }
    let home = crate::folders::expand(crate::folders::HOME);
    let roots: Vec<PathBuf> = cfg.roots.iter().map(|r| if r == "~" { home.clone() } else { crate::background::expand(r) }).collect();
    let hidden = cfg.hidden;
    let seq = app.ui.fc.find.clone();
    let _ = app.handle().insert_source(calloop::timer::Timer::from_duration(std::time::Duration::from_millis(120)), move |_, _, app: &mut App| {
        if seq.load(Ordering::SeqCst) == g {
            let seq2 = seq.clone();
            let q2 = q.clone();
            let roots = roots.clone();
            crate::files::background(app, move || crate::files::walk(&roots, &q2, hidden, &seq2, g).0, move |app, hits| found(app, g, hits));
        }
        calloop::timer::TimeoutAction::Drop
    });
}

fn found(app: &mut App, g: u64, hits: Vec<crate::files::Hit>) {
    if app.ui.fc.find.load(Ordering::SeqCst) != g {
        return;
    }
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let here: BTreeSet<PathBuf> = d.all[..d.local].iter().map(|e| e.at.clone().unwrap_or_else(|| d.dir.join(&e.name))).collect();
    let mut n = 0;
    for h in hits {
        if n >= FOUND || here.contains(&h.path) || (!d.recent && h.path.parent() == Some(d.dir.as_path())) {
            continue;
        }
        let m = std::fs::metadata(&h.path).ok();
        let mtime = m.as_ref().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |x| x.as_secs() as i64);
        let size = m.as_ref().filter(|m| !m.is_dir()).map_or(0, |m| m.len());
        d.all.push(Entry { name: h.name, dir: h.is_dir, size, mtime, at: Some(h.path) });
        d.shown.push(d.all.len() - 1);
        n += 1;
    }
    if n > 0 {
        view::draw(app);
    }
}

pub(crate) fn keep_in_view(d: &mut Dlg) {
    let rows = view::rows_fit(d);
    d.sel = d.sel.min(d.shown.len().saturating_sub(1));
    if d.sel < d.top {
        d.top = d.sel;
    } else if rows > 0 && d.sel >= d.top + rows {
        d.top = d.sel + 1 - rows;
    }
}

/// Whether the filter lets `e` be picked (folders always are; in a folder pick files never; when
/// saving every file).
pub fn pickable(d: &Dlg, e: &Entry) -> bool {
    if e.dir {
        return true;
    }
    if d.req.directory {
        return false;
    }
    // Saving may take any name: a file of another type is still a name to save over.
    if d.req.kind != Kind::Open {
        return true;
    }
    d.req.filter.and_then(|i| d.req.filters.get(i)).is_none_or(|f| f.matches(&e.name))
}

pub fn current(d: &Dlg) -> Option<&Entry> {
    d.shown.get(d.sel).map(|&i| &d.all[i])
}

/// Up one folder, the one left selected.
fn up(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_ref() else { return };
    if d.recent {
        return go(app, d.dir.clone(), None);
    }
    let Some(parent) = d.dir.parent().map(Path::to_path_buf) else { return };
    let from = d.dir.file_name().map(|n| n.to_string_lossy().into_owned());
    go(app, parent, from);
}

/// A typed path (`~/…`, `/…`): the folder it names, or its folder with the rest typed as a filter.
fn jump(app: &mut App) -> bool {
    let Some(d) = app.ui.fc.open.as_ref() else { return false };
    if !d.q.starts_with(['~', '/']) {
        return false;
    }
    let p = crate::folders::expand(d.q.trim_end_matches('/').trim());
    let p = if p.as_os_str().is_empty() { PathBuf::from("/") } else { p };
    if p.is_dir() {
        go(app, p, None);
        return true;
    }
    // A file: its folder, the file selected (Enter again picks it). A name that isn't there
    // takes the best match listed below it (the caller's Enter on the selection).
    if let (true, Some(dir), Some(name)) = (p.exists(), p.parent().filter(|d| d.is_dir()), p.file_name()) {
        let name = name.to_string_lossy().into_owned();
        go(app, dir.to_path_buf(), Some(name));
        return true;
    }
    false
}

// ---------------------------------------------------------------------------------------------
// Answers

/// Enter in the list: a folder opens, a file is picked (save: its name goes to the field).
fn activate(app: &mut App) {
    if jump(app) {
        return;
    }
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let Some(e) = current(d).cloned() else { return };
    let path = full(d, &e);
    if e.dir {
        return go(app, path, None);
    }
    if !pickable(d, &e) {
        return;
    }
    match d.req.kind {
        Kind::Open if d.marks.is_empty() => accept(app, vec![path]),
        Kind::Open => accept_marked(app),
        // A file from elsewhere: its folder, then the same as one here.
        Kind::Save if e.at.is_some() => {
            let Some(dir) = path.parent().map(Path::to_path_buf) else { return };
            go(app, dir, Some(e.name.clone()));
            if app.ui.fc.open.as_ref().and_then(current).is_some_and(|c| c.name == e.name && c.at.is_none()) {
                activate(app);
            }
        }
        Kind::Save => {
            d.name = Field::new(&e.name);
            d.name.anchor = 0;
            d.name.cur = model::split_ext(&e.name).0.len();
            d.focus = Focus::Name;
            confirm(app);
        }
        Kind::SaveFiles => {}
    }
}

/// Opening the marked entries (Enter with marks, the button).
fn accept_marked(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_ref() else { return };
    let mut paths: Vec<PathBuf> = d.marks.iter().cloned().collect();
    if paths.is_empty() {
        match current(d) {
            Some(e) if pickable(d, e) && (!e.dir || d.req.directory) => paths.push(full(d, e)),
            _ => return,
        }
    }
    accept(app, paths);
}

/// The primary button / Ctrl+Enter: open the marked or selected entries, take this folder, or save.
pub(crate) fn primary(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_ref() else { return };
    match d.req.kind {
        Kind::Open if d.req.directory => {
            let paths: Vec<PathBuf> = match () {
                _ if !d.marks.is_empty() => d.marks.iter().cloned().collect(),
                // In Recent there is no folder of its own: the selected one.
                _ if d.recent => match current(d).filter(|e| e.dir) {
                    Some(e) => vec![full(d, e)],
                    None => return,
                },
                _ => vec![d.dir.clone()],
            };
            accept(app, paths);
        }
        Kind::Open => accept_marked(app),
        Kind::Save | Kind::SaveFiles => confirm(app),
    }
}

/// Save: the name in this folder; existing files are asked about first.
fn confirm(app: &mut App) {
    let Some(d) = app.ui.fc.open.as_mut() else { return };
    let targets: Vec<PathBuf> = match d.req.kind {
        Kind::Save => {
            let name = d.name.text.trim().to_string();
            if name.is_empty() {
                return;
            }
            let p = if name.starts_with(['~', '/']) { crate::folders::expand(&name) } else { d.dir.join(&name) };
            if p.is_dir() {
                return go(app, p, None);
            }
            vec![p]
        }
        Kind::SaveFiles => d.req.files.iter().filter_map(|f| f.file_name()).map(|n| d.dir.join(n)).collect(),
        Kind::Open => return,
    };
    let exist: Vec<PathBuf> = targets.iter().filter(|p| p.exists()).cloned().collect();
    if !exist.is_empty() && d.ask.is_none() {
        d.ask = Some((exist, 0));
        return view::show(app);
    }
    d.ask = None;
    accept(app, targets);
}

/// Answers with `paths`; they count as used (Recent, the panel's file search) and their folder
/// becomes the app's last one.
fn accept(app: &mut App, paths: Vec<PathBuf>) {
    let Some(d) = take(app) else { return };
    if app.ui.search.frecency.is_none() {
        app.ui.search.frecency = Some(crate::frecency::Frecency::open(crate::frecency::default_path()));
    }
    if let Some(f) = app.ui.search.frecency.as_mut() {
        for p in &paths {
            f.bump(&format!("file:{}", p.display()));
        }
    }
    let folder = if d.recent || d.req.directory { paths.first().and_then(|p| p.parent()).map(Path::to_path_buf) } else { Some(d.dir.clone()) };
    if let Some(f) = folder {
        recent::set_last_folder(&d.req.app_id, &f);
    }
    let mut res = PropMap::new();
    let uris: Vec<String> = paths.iter().map(|p| model::uri(p)).collect();
    res.insert("uris".into(), crate::capture::portal::v(uris));
    if !d.req.choices.is_empty() {
        let c: Vec<(String, String)> = d.req.choices.iter().map(|c| (c.id.clone(), c.value.clone())).collect();
        res.insert("choices".into(), crate::capture::portal::v(c));
    }
    if let Some(f) = d.req.filter.and_then(|i| d.req.filters.get(i)) {
        res.insert("current_filter".into(), crate::capture::portal::v((f.name.clone(), f.raw.clone())));
    }
    let mut req = d.req;
    if let Some(done) = req.done.take() {
        done(app, paths);
    }
    finish(app, req, OK, res);
    next(app);
}

/// Esc / Cancel.
pub(crate) fn cancel(app: &mut App) {
    let Some(d) = take(app) else { return };
    finish(app, d.req, CANCELLED, PropMap::new());
    next(app);
}

/// Closes the open dialog (surface, renders, a running search).
fn take(app: &mut App) -> Option<Dlg> {
    let d = app.ui.fc.open.take()?;
    app.destroy(&Role::FileChooser(d.out.clone()));
    app.ui.fc.find.fetch_add(1, Ordering::SeqCst);
    preview::clear();
    Some(d)
}

fn finish(app: &mut App, mut req: Req, code: u32, res: PropMap) {
    app.ui.fc.answered += 1;
    if let Some(ret) = req.ret.take() {
        crate::capture::portal::answer(app, ret, code, res);
    }
    if let Some(done) = req.done.take() {
        done(app, Vec::new());
    }
}

// ---------------------------------------------------------------------------------------------
// Input and introspection

/// luneo's file chooser, over the asking window.
pub static SURFACE: Surface = Surface {
    draw: |app, _| view::draw(app),
    pointer: |app, ev| {
        if app.ui.fc.open.is_some() {
            view::pointer(app, ev);
        }
    },
    images: image_done,
    ..SILENT
};

/// A key while it has the keyboard. False: not its.
pub fn key(app: &mut App, k: &KeyIn) -> bool {
    let ours = app.ui.fc.open.is_some() && matches!(app.kb_role, Some(Role::FileChooser(_)));
    if ours {
        view::key(app, k);
    }
    ours
}

/// An image arrived: the preview may be it.
fn image_done(app: &mut App) {
    if app.ui.fc.open.as_ref().is_some_and(|d| matches!(d.pv.as_ref().map(|p| &p.look), Some(preview::Look::Image(_)))) {
        view::draw(app);
    }
}

pub fn state(app: &App) -> serde_json::Value {
    let st = &app.ui.fc;
    let open = st.open.as_ref().map(|d| {
        json!({
            "kind": format!("{:?}", d.req.kind),
            "app_id": d.req.app_id,
            "title": d.req.title,
            "dir": d.dir,
            "recent": d.recent,
            "query": d.q,
            "selected": current(d).map(|e| e.name.clone()),
            "marks": d.marks,
            "hidden": d.hidden,
            "focus": format!("{:?}", d.focus),
            "name": d.name.text,
            "ask": d.ask.as_ref().map(|(p, s)| json!({ "paths": p, "selected": s })),
            "filter": d.req.filter.and_then(|i| d.req.filters.get(i)).map(|f| f.name.clone()),
            "filters": d.req.filters.iter().map(|f| f.name.clone()).collect::<Vec<_>>(),
            "choices": d.req.choices.iter().map(|c| json!({ "id": c.id, "value": c.value })).collect::<Vec<_>>(),
            "rows": d.shown[..d.nlocal].iter().take(40).map(|&i| d.all[i].name.clone()).collect::<Vec<_>>(),
            "found": d.shown[d.nlocal..].iter().map(|&i| full(d, &d.all[i])).collect::<Vec<_>>(),
            "preview": d.pv.as_ref().map(|p| match &p.look {
                preview::Look::None => json!("none"),
                preview::Look::Pending => json!("pending"),
                preview::Look::Image(f) => json!({ "image": f }),
                preview::Look::Text(l) => json!({ "text_lines": l.len() }),
                preview::Look::Folder(v, n) => json!({ "folder": v.len(), "count": n }),
            }),
            "error": d.err,
            "parent": d.req.parent,
            "agent": d.agent,
        })
    });
    json!({ "open": open, "queued": st.queue.len(), "answered": st.answered })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bookmark_paths_are_unescaped() {
        assert_eq!(unescape("/home/user/My%20Files"), "/home/user/My Files");
        assert_eq!(unescape("/a%2"), "/a%2");
    }
}
