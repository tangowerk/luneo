//! Screenshots and recordings stay in the notifications: each has its row there with a small picture until it
//! is removed there, or its file is gone. They survive a restart of luneod and don't count against
//! `[notify] max`. Those agents take for themselves aren't among them.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::wl::Shot;
use crate::app::App;
use crate::notify::{ImageHint, Request};

/// The oldest go beyond this (from the list, never the file).
const MAX: usize = 30;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Shot,
    Edited,
    Recording,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Entry {
    pub path: PathBuf,
    pub kind: Kind,
    /// The notification's title and text.
    title: String,
    body: String,
    /// What the frame says below "Screenshot": app, size.
    pub note: String,
    /// Unix seconds.
    created: u64,
    opened: bool,
    /// A recording's picture (a file of ours).
    thumb: Option<PathBuf>,
}

impl Entry {
    pub fn name(&self) -> &'static str {
        match self.kind {
            Kind::Shot => "Screenshot",
            Kind::Edited => "Edited picture",
            Kind::Recording => "Recording",
        }
    }

    /// The file its small picture comes from.
    pub fn picture(&self) -> Option<&Path> {
        if self.kind == Kind::Recording { self.thumb.as_deref() } else { Some(&self.path) }
    }
}

/// By notification id.
#[derive(Default)]
pub struct Kept(HashMap<u32, Entry>);

impl Kept {
    pub fn get(&self, nid: u32) -> Option<&Entry> {
        self.0.get(&nid)
    }

    /// The file of `nid`, when it is a recording (`video`) or a picture (else).
    pub fn path(&self, nid: u32, video: bool) -> Option<PathBuf> {
        self.0.get(&nid).filter(|e| (e.kind == Kind::Recording) == video).map(|e| e.path.clone())
    }
}

fn dir() -> PathBuf {
    crate::appinfo::notes::state_dir().join("captures")
}

fn actions(kind: Kind) -> Vec<(String, String)> {
    let list: &[(&str, &str)] = if kind == Kind::Recording {
        &[("default", "Open"), ("folder", "Folder"), ("copy", "Copy path"), ("gif", "GIF"), ("mp4", "Small MP4"), ("delete", "Delete")]
    } else {
        &[("default", "Open"), ("edit", "Edit"), ("folder", "Folder"), ("text", "Text"), ("ask", "Ask AI"), ("copy", "Copy"), ("delete", "Delete")]
    };
    // "edit" only while the editor is on.
    list.iter().filter(|(k, _)| *k != "edit" || super::edit::on()).map(|(k, l)| (k.to_string(), l.to_string())).collect()
}

fn request(e: &Entry) -> Request {
    Request {
        app: "luneo".into(),
        summary: e.title.clone(),
        body: crate::notify::markup::escape(&e.body),
        image: e.picture().map(|p| ImageHint::Path(p.to_string_lossy().into_owned())),
        actions: actions(e.kind),
        icon: "org.gnome.Screenshot".into(),
        timeout: -1,
        ..Default::default()
    }
}

/// A capture is finished: its notification (`toast`: shown at once, else only in the list).
#[allow(clippy::too_many_arguments)]
pub fn add(app: &mut App, path: &Path, kind: Kind, title: &str, body: &str, note: &str, picture: Option<Shot>, toast: bool) {
    let thumb = picture.and_then(|s| {
        let to = dir().join(format!("{}.png", path.file_stem()?.to_string_lossy()));
        let r = super::out::png(&s).and_then(|d| std::fs::create_dir_all(dir()).and_then(|_| std::fs::write(&to, d)).map_err(|e| e.to_string()));
        r.map_err(|e| eprintln!("luneod: {}: {e}", to.display())).ok().map(|_| to)
    });
    let e = Entry {
        path: path.to_path_buf(),
        kind,
        title: title.into(),
        body: body.into(),
        note: note.into(),
        created: crate::items::unix_now(),
        opened: false,
        thumb,
    };
    let nid = crate::notify::notify(app, Request { silent: !toast, ..request(&e) });
    if nid == 0 {
        return;
    }
    // The same file again (edited in place): one row.
    let mut old: Vec<u32> = app.cap.kept.0.iter().filter(|(n, x)| **n != nid && x.path == e.path).map(|(n, _)| *n).collect();
    app.cap.kept.0.insert(nid, e);
    old.extend(surplus(&app.cap.kept.0, MAX + old.len()));
    for n in old {
        crate::notify::close(app, n, 1);
    }
    save(app);
}

/// The oldest beyond `max`.
fn surplus(all: &HashMap<u32, Entry>, max: usize) -> Vec<u32> {
    let mut v: Vec<(u64, u32)> = all.iter().map(|(n, e)| (e.created, *n)).collect();
    v.sort_unstable();
    v.truncate(v.len().saturating_sub(max));
    v.into_iter().map(|(_, n)| n).collect()
}

/// Notification `nid` is gone.
pub fn closed(app: &mut App, nid: u32) {
    let Some(e) = app.cap.kept.0.remove(&nid) else { return };
    // Its picture is ours; the recording stays.
    if let Some(p) = e.thumb.filter(|p| !app.cap.kept.0.values().any(|x| x.thumb.as_ref() == Some(p))) {
        let _ = std::fs::remove_file(p);
    }
    save(app);
}

/// Notification `nid` was opened.
pub fn opened(app: &mut App, nid: u32) {
    if let Some(e) = app.cap.kept.0.get_mut(&nid)
        && !e.opened
    {
        e.opened = true;
        save(app);
    }
}

fn save(app: &App) {
    let mut v: Vec<&Entry> = app.cap.kept.0.values().collect();
    v.sort_by_key(|e| e.created);
    let file = dir().join("list.json");
    let tmp = file.with_extension("tmp");
    let r = std::fs::create_dir_all(dir())
        .and_then(|_| std::fs::write(&tmp, serde_json::to_vec_pretty(&v).unwrap_or_default()))
        .and_then(|_| std::fs::rename(&tmp, &file));
    if let Err(e) = r {
        eprintln!("luneod: {}: {e}", file.display());
    }
}

/// luneod started: the captures of before are back in the list, without a toast.
pub fn restore(app: &mut App) {
    let Ok(s) = std::fs::read(dir().join("list.json")) else { return };
    let list: Vec<Entry> = match serde_json::from_slice(&s) {
        Ok(v) => v,
        Err(e) => {
            eprintln!("luneod: captures: {e}");
            return;
        }
    };
    for e in list.into_iter().filter(|e| e.path.is_file()) {
        let nid = crate::notify::notify(app, Request { silent: true, since: Some((e.created, e.opened)), ..request(&e) });
        if nid != 0 {
            app.cap.kept.0.insert(nid, e);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(created: u64) -> Entry {
        Entry {
            path: format!("/p/{created}.png").into(),
            kind: Kind::Shot,
            title: String::new(),
            body: String::new(),
            note: String::new(),
            created,
            opened: false,
            thumb: None,
        }
    }

    #[test]
    fn the_oldest_go_first() {
        let all: HashMap<u32, Entry> = [(7, entry(30)), (8, entry(10)), (9, entry(20))].into();
        assert_eq!(surplus(&all, 3), Vec::<u32>::new());
        assert_eq!(surplus(&all, 1), vec![8, 9]);
    }

    #[test]
    fn a_recording_shows_its_own_picture() {
        let mut e = entry(1);
        assert_eq!(e.picture(), Some(Path::new("/p/1.png")));
        e.kind = Kind::Recording;
        assert_eq!(e.picture(), None);
    }
}
