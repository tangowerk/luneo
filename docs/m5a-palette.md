# M5a: command palette (2026-12-02)

One search-first palette over apps, windows, actions and settings, opened with the info panel
(Super+K in the dev binds; `luneo palette`, action `palette.toggle`). The AI language input
follows in M5b.

## Pieces
- **Surface** (`palette.rs`): role `palette`, a fixed-size layer surface centred on the
  focused monitor (sized for the largest box: input, 8 rows, footer); the box grows downward
  inside it. It takes the exclusive keyboard; the strip gives its keyboard up while the
  palette is open. Clicks on the transparent part close palette and panel. The palette draws
  with the panel's enter motion and disappears at once on close.
- **Entries**: windows (`j/clients`, queried on open, focus history order), apps (desktop
  files from `$XDG_DATA_HOME` and `$XDG_DATA_DIRS`, re-scanned only when a directory mtime
  changed; `NoDisplay`, `Hidden`, `OnlyShowIn`/`NotShowIn` honoured), all registry actions
  (except `palette.*`; actions with required params complete into the input), settings (one
  entry per theme, scalar config keys with their values; bools toggle on Enter) and Undo
  (with the dry-run effect of the newest journal entry).
- **Query**: nucleo fuzzy score over title + keywords (a title match counts 1.5×) plus a
  small kind bias and frecency (`$XDG_STATE_HOME/luneo/frecency.json`, uses weighted by age).
  Since 2026-12-24 the full search ranks by fit first, see "Order of the full search".
  Empty query: recently used entries, then windows by focus history. Commands with arguments
  are built from the query and validated by a dry run (errors in the detail): CLI shortcuts
  (`volume 30`, `mic mute`, `brightness 50`, `ws 2`), `action.name k=v`, and
  `<setting words> <value>` (`osd timeout 3000`). Prefixes: `=` calculator (Enter copies via
  wl-copy), `>` shell (Enter: terminal via xdg-terminal-exec, Shift+Enter: background with a
  notice on failure), `?` web search (`palette.web_search`, default Google).
- **Keys**: ↑/↓, Ctrl+N/P/J/K, PgUp/PgDn; Enter runs, Tab opens sub-actions (apps: launch on
  an empty workspace, desktop actions; windows: focus, move to the current workspace, close;
  actions: dry run; settings: reset), Esc goes back / closes; Backspace, Ctrl+Backspace,
  Ctrl+W, Ctrl+U edit. Irreversible actions show their effect and need a second Enter.
  Theme entries preview live while selected; Esc or moving away restores the theme.
- **Launching** (`spawn.rs`): `uwsm app -- <id>[:<action>]` (own systemd scope), without uwsm
  the Exec line through Hyprland. Children are reaped through a pidfd on the event loop; the
  signal mask is reset in the child. New actions: `app.launch`, `window.focus`, `window.move`
  (reversible), `palette.show/hide/toggle/type` (`type` feeds keys for tests).
- **Keyboard input** now carries the xkb text and modifiers (`KeyIn`).

## Measurements
`WHAT=palette scripts/measure-panel.sh <pid>`, 81 apps indexed, the author's desktop.

| | PSS | wakeups/s | CPU |
|---|---|---|---|
| closed (no Hyprland events) | 15.4 MB | 0.17 | 0 % |
| palette + panel open | 18.1 MB | 2.0 (load + clock tick) | 0.3 % |
| closed again | 18.1 MB | 0.07 (one-off free timers) | 0 % |
| with Hyprland connected | 16.0 / 18.3 MB | ~2 (title events of the terminal) | |

Open: 1.6–4.8 ms (desktop scan cached after the first open). Keystroke to committed frame
0.6–4 ms at typing pace (search ~0.1 ms). Bursts faster than one frame (IPC-typed keys) wait
up to 100 ms for a free image: Hyprland releases the previous image late; a third image did
not help, so double buffering stays.

## Not in M5a
Cursor movement inside the query, paste, app icons, match highlighting, AI input (M5b).

## Order of the full search (2026-12-24, `palette/rank.rs`)

- First how well the name fits: chosen for this query before (twice or more) · whole title · title starts with it · starts a word of
  the title · starts a keyword · somewhere inside. Actions, bookmarks and history count one step less where only a word fits.
- Only inside one step: the kind (apps, windows, system …), how often and how lately it was used (grows ever slower, at most 40
  points), what was chosen for this query or a longer one, short titles.
- Scattered letters ("chrme" → Google Chrome) only when nothing else fits, and only in titles.
- The best four stand on top without a heading, their kind on the right; the rest under group headings.
- Files come last; a query with a dot or a slash (`podcasts.md`, `docs/pod`) has them right after titles that start with it. They
  arrive later than the rest: the selected row stays selected, so Enter never runs something that just appeared.
- The file search skips git worktrees of a repository it searches anyway, `src` and `pkg` of an AUR package's folder (PKGBUILD
  and .SRCINFO) and Go's `pkg/mod`.
- Choices are kept as `pick:QUERY<tab>KEY` in `frecency.json` (only this computer; Setup → Privacy deletes them too).
