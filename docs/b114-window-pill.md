# Window pill (B-114, 2026-12-08)

> History: removed in R3 (2026-12-16, the author): the bar above each window (docs/r3-window-header.md)
> replaced the pill and its card (Super+I, `window.info`); `[desktop] window_pill` is retired.

The title bar, rethought (mockup `mockups/window-pill`, the author chose variant A).

- Revised the same day (the author): every visible window carries its own pill, permanently, in its top
  right corner (one line, 38 px high with 14 px text since the author asked for a bigger pill, layer
  `top`, namespace `luneo-pill`, 8 px inset on both sides). Its corner radius is Hyprland's
  `decoration:rounding` minus the inset, so its corner runs parallel to the window's (the author);
  `rounding_power` isn't followed (luneo draws circular corners). The focused window
  shows its pill only for 3 s after it got the focus; instead it has a quiet accent frame:
  Hyprland's border (`[focus] border`, default on: `border_size = 2`, active border accent
  gradient dd→40 at 45°, inactive transparent; the user's own `[hypr.general]` values win).
  No pill for windows under 200×90, under a window drawn above (pinned > floating > tiled, list
  order within), on a monitor with a fullscreen window, while locked or with the screens off,
  and where a recording would catch it.
- Name of what the window is, then (muted) what happens in it, or the app.
  - Claude Code (agents session whose terminal is the window): "Claude Code" + project, tool and
    target / the permission question / its last sentence, state dot (working, waiting, done) with
    time, context bar (amber above 80 %).
  - Terminals: shell directory (~), the running command; editors (nvim, hx …) show the file.
  - Browsers: page title without the " - Google Chrome" suffix.
  - Media (MPRIS player matching the class): title, artist.
  - Others: cleaned title + app name; tags floating / pinned.
  Paths outside ~ only by their last component.
- Click on a pill, or Super+I for the focused window (`window.info [address=…]`): the card under it with project/directory/page rows, the window
  row (app · workspace · monitor · size) and actions float f, full m, pin p, hide h, move 1…9 (the
  monitor's workspace slots), close q; a waiting Claude Code session adds allow a / deny d. ←/→ and
  Enter, Esc. A click elsewhere closes it. Over a fullscreen window Super+I still opens it.
  Actions go through luneo's actions (journal, undo).
- Cost: Hyprland sends no event for moves and resizes. With a floating window visible the pills
  look at `j/clients` twice a second (only tiled: every 5 s, for mouse resizes), and at 30 Hz for
  a second after something moved. Content is recomputed on events; title changes only count for
  windows that show a pill (at most once a second); a moved pill only gets a new margin.
  Measured on the author's session with two pills: 0.6–1.1 wakeups/s (before pills: 0.7);
  `jq '.winpill | {looks, full_looks}'` counts the looks.
- Off: `[desktop] window_pill = false`. State: `luneo --json introspect | jq .winpill`.

Known limits: a terminal whose title doesn't change (fixed `--title`) refreshes its running
command only on focus changes; browsers show no URL (titles don't carry it); the pill sits over
each window's top-right corner.
