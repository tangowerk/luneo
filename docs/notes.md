# Notes

A feature: `docs/apps.md` has the interface with luneod, `apps/notes/app.toml` what it offers there.

## Files
- One Markdown file per note in one folder: `~/Documents/Notes` (the documents folder of `user-dirs.dirs`), another one in
  Setup → Features → Notes (`[app.notes] folder`). Files that are there stay where they are when it changes.
- `Inbox/` for what belongs to nothing yet, `Projects/NAME/` for a project folder, `Apps/NAME/` for an app, and any folder of
  one's own. A note never goes into a project's repository. Tags are `#words` in the text; a box is `- [ ]`.
- `.luneo/places.json` says which project or app has which folder, `.luneo/lists.json` which note is an app's checklist.
  `.trash/` holds deleted notes for 30 days.
- The file is named after the title (the first line). A new title renames it only when luneo named it.
- Written elsewhere while it is being changed here: both versions stay, the later one as `NAME (other version DATE).md`.
- The notes of luneo before this (`~/.local/state/luneo/workspace-notes.json`) move in once; the file stays beside it as
  `….before-notes-app`.

## Programs
- `apps/notes/store` (library `luneo-notes-store`): the folder. The window and luneod both use it; there is no service.
- `apps/notes/window` (`luneo-notes`): the window; `--quick` is the popup of Super+N, `--note ID` shows a note (in the window
  that is open already, through `$XDG_RUNTIME_DIR/luneo-notes.sock`).
- luneod (`appinfo/notes.rs`): the Notes status chip, `+` in the search and the actions. It reads only the folders it shows
  and remembers them until inotify says that something changed.

## The window
The text in the middle, styled while it is typed: marks (`#`, `**`, `- [ ]`) show only in the line with the cursor. At the right the
open boxes and tags of the note and the latest others. Ctrl+P finds notes, folders and #tags, Ctrl+N makes a note, Ctrl+M moves it,
Ctrl+Enter ticks a box, Ctrl+Shift+D deletes; F1 lists the keys. It saves by itself shortly after the last key.

Super+N writes a quick note: for the project or app in front, else into the inbox; the popup says which, Tab changes it.

## Agents
`app.notes` reads, `app.note` adds or changes, `app.unnote` removes, `app.checklist` sets the checklist. A coding agent reads the
notes of the project it works in and adds to them without asking (MCP and `luneo run` from its shell alike); a call that names no
app means that project. Everything else (other projects, the inbox, changing, removing) needs the user's grant.
