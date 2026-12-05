# M11b – workspaces + windows overview (2026-12-05)

The panel's dashboard (empty query) shows the workspaces in its main area (`crates/luneod/src/overview.rs`):

- **What:** workspaces with windows plus the visible ones, grouped by monitor (left to right),
  minimized windows in a row below. Each workspace is a box in its monitor's shape; windows are
  rectangles at their real position with a snapshot, a title bar (icon + caption) and the focused
  window outlined.
- **Layout:** monitors side by side when each monitor's boxes fit one row, else stacked; the
  larger boxes win. Box height ≤ 260 and the overview takes at most ~68 % of the main area;
  the recent list gets the rest.
- **Snapshots:** taken once when the panel opens, one window at a time (one ext-image-copy grab
  in flight keeps the peak low), focused window first, resampled to ≤ 480 px. Dropped when the
  card has faded out (`overview::release`). No live streams. Until a snapshot arrives, the icon.
- **Identity (B-012):** terminals show what they work on instead of their title: "Claude Code ·
  ~/projects/x" when a `claude` process runs below the terminal, else the directory of the
  newest process (kitty's `kitten` helpers skipped). Read on open and for new windows; also in
  the window search results (detail + search text).
- **Keys** (Up from the top of the list enters the overview, at the focused window): arrows
  move spatially between windows / empty visible workspaces / minimized windows (Down below
  the last row → list, Right at the edge → feed); Enter switches (minimized: restores);
  Tab opens the window menu (switch, minimize, move to another monitor's visible workspace,
  move to workspace 1–0, close); Delete closes; a digit moves the window to that workspace
  (0 = 10) and stays in the panel.
- **Mouse:** click a window switches to it (a press sets no keyboard selection; only the keyboard selection uses the accent, the active window has a quiet light edge); drag it onto another workspace box moves it there
  (the box lights up; a miniature of the window with its snapshot follows the pointer, keeping the grab point, enlarged to ≥ 140 px when tiny); click a minimized window
  restores it; click a box's header/background switches to the workspace.

Checks: `luneo --json introspect | jq .ui.overview` (groups, captions, snapshot flags, pending
grabs). `panel.snapshot` shows the overview; window images need a third snapshot run (grabs are
asynchronous, the renderer loads them on the next paint). Snapshots keep the window images until
the panel is opened and closed once.
