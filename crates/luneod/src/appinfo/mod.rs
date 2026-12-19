//! What luneo knows about an app beyond its window (B-199): the folder a terminal works in (its
//! identity `dir:<folder>`), git facts of that folder, and the notes and checklist hung on the
//! app's identity, shown in the frame's app list and edited in place.
//!
//! - folder.rs: the folder of each window (found, or picked by hand);
//! - git.rs: git facts per folder;
//! - notes.rs: notes and the checklist per identity (`app.note`, `app.checklist`);
//! - note.rs: the small editor a note is written in.

pub mod folder;
pub mod git;
pub mod note;
pub mod notes;

use crate::app::App;

#[derive(Default)]
pub struct State {
    pub folders: folder::Folders,
    pub git: git::Cache,
    /// The note being written (note.rs).
    pub note: Option<note::Edit>,
    pub notes: notes::State,
}

/// The project folder of the focused app (a terminal's identity), as `~/…`.
pub fn focused_dir(app: &App) -> Option<String> {
    let k = crate::frame::told_key(app, app.core.wm.focus.0)?;
    k.strip_prefix("dir:").map(str::to_string)
}

/// The notes key of the focused app (None: no app has the focus).
pub fn focused_key(app: &mut App) -> Option<String> {
    let id = app.core.wm.focus.0;
    app.core.wm.windows.iter().any(|w| w.id == id).then(|| notes::app_key(app, id))
}

/// Something the app list shows about an app changed (a folder, git, a note).
pub fn changed(app: &mut App) {
    crate::frame::touch(app);
}
