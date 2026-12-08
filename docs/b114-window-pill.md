# Window pill (B-114, 2026-12-08)

The title bar, rethought (mockup `mockups/window-pill`, KC chose variant A).

- One pill per monitor, top right (layer `top`, namespace `luneo-pill`, 12 px from the corner),
  about the focused window on that monitor (lowest `focusHistoryID` on its active or open
  special workspace). Hidden on fullscreen, while locked, on an empty workspace and when its
  corner is in a running recording.
- Line 1: what the window is, then the app; line 2: what happens in it.
  - Claude Code (agents session whose terminal is the window): "Claude Code" + project, tool and
    target / the permission question / its last sentence, state dot (working, waiting, done) with
    time, context bar (amber above 80 %).
  - Terminals: shell directory (~), the running command; editors (nvim, hx …) show the file.
  - Browsers: page title without the " - Google Chrome" suffix.
  - Media (MPRIS player matching the class): title, artist.
  - Others: cleaned title + app name; tags floating / pinned.
  Paths outside ~ only by their last component.
- Click or Super+I (`window.info`): the card under it with project/directory/page rows, the window
  row (app · workspace · monitor · size) and actions float f, full m, pin p, hide h, move 1…9 (the
  monitor's workspace slots), close q; a waiting Claude Code session adds allow a / deny d. ←/→ and
  Enter, Esc. A click elsewhere closes it. Over a fullscreen window Super+I still opens it.
  Actions go through luneo's actions (journal, undo).
- Cost: no timer. Recomputed on Hyprland events (title changes of the active window at most once
  a second), repainted only when the derived content changed. Measured on KC's session with
  Claude Code's title spinning: 0.7 wakeups/s, 0.03 % CPU.
- Off: `[desktop] window_pill = false`. State: `luneo --json introspect | jq .winpill`.

Known limits: a terminal whose title doesn't change (fixed `--title`) refreshes its running
command only on focus changes; browsers show no URL (titles don't carry it); the pill sits over
the window's top-right corner (variant A), a reserved strip would be a later option.
