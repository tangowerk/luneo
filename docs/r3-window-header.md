# R3: window headers (2026-12-16, B-176)

> History: window headers were removed from luneo-wm and luneod on 2026-12-25 (luneo_wm_v1 v36). This page describes what was built then.

A 22 px bar above every tiled or floating window: the folder the window works in, git, the notes
of that folder and the window's agent. Variant A of `mockups/r3-header` ("bar in the frame").

## What it shows
- Left: the folder's name (bold, in the accent colour on the focused window), git branch,
  `±N` changed files, `↑N` commits to push. A window without a folder: its app and title.
- Right: the number of notes of the folder, the agent as a dot and a word (working, needs you,
  idle).
- Super held: the bar shows its buttons instead (Notes, + Note, Folder ›, Move ›); Super+click
  on a bar clicks a button (luneo-wm starts no move or swap on a header).
- The pointer resting on a bar (350 ms) or a click on it opens the drop-down below its right end:
  the folder's notes as paper notes (a click edits one), + Note, Folder ›, Move ›, and the
  agent's Session › (jumps to the agent). It closes when the pointer has been off bar and
  drop-down for 300 ms. It never takes the keyboard (resting the pointer on a bar must not take
  the keys from the window below); the note editor does.

## The folder of a window
Only shown, never used to place a window (R2: no folder routing). In this order:
1. picked by hand: Folder › (panel folder mode, `window.folder address=… dir=…`, reversible;
   `dir` empty goes back to the found one); kept until the window closes;
2. the Claude Code session in the window (its working directory);
3. a terminal: the working directory of its newest process (`launch::identity`);
4. a path in the title;
5. the folder most of its open files lie in (non-terminals).

A found directory counts as its root (`wsdir::root`: the git repository, else the folder right
under ~/projects); `~` and `~/projects` themselves count as none. Steps 3–5 read `/proc`: only
when the title changed, at most every 2 s per window (Claude Code animates its title), and once
more 2 s later if the title changed meanwhile. Git is read with `git status --porcelain=v2
--branch` in the background, at most every 15 s per folder, and only when bars repaint.

Notes belong to the folder (`workspace.note workspace=~/projects/x`); `workspace.note` without
a workspace goes to the focused window's folder.

## How it is drawn
- luneod draws each bar as a world surface and hands it to luneo-wm with
  `luneo_wm_v1.set_header(surface, window, 22)` (v19). luneo-wm takes the height from a tiled or
  maximized window's tile; a floating window keeps its size and the bar sits above it. luneo-wm
  draws the bar with its window (same stacking, same clip: the bar's top corners round, the
  content's top corners square; on the map too) and hit-tests it with the window
  (`Wm::window_under`). No bar on fullscreen windows, games, dialogs or minimized windows;
  `window_flags` bit 32 says whether one is shown.
- `luneo_wm_v1.super_held` (v19, luneod only) tells when Super goes down or up (also the test
  modifiers of `test_mods` / `luneo-wm msg mods 64`).
- Bars repaint only when what they show changes (signature hash); idle: no commits, no wakeups.
- Setup → Desktop → "Bar above each window" (`[desktop] window_header`, default on).

## Checks
- `luneo --json introspect | jq .header` (bars with folder/git/notes/agent, hover, drop-down,
  manual folders, counters); `luneo-wm msg state | jq '.windows[] | [.id,.y,.h,.flags]'`.
- Guest (2026-12-16): bars on tiled and floating windows, none in fullscreen, on the map scaled
  with their windows; hover opens the drop-down, + Note writes a note into the folder, a click on
  a note edits it, Super (msg mods 64) shows the buttons, Super+click Folder › opens the folder
  mode and Enter sets the folder, `luneo undo` takes it back, a fake Claude Code session shows
  "needs you"; switching `[desktop] window_header` off and on gives the windows their 22 px back
  and takes them again. luneod idle: 0 commits and ~0.4 context switches/s over 10 s with three
  bars.

## The window pill is gone
The author (2026-12-16): the bar replaces the window pill (B-114) entirely: winpill.rs, its card
(Super+I, `window.info`) and `[desktop] window_pill` (retired key) were removed.
