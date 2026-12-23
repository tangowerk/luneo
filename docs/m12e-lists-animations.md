# M12e – Rules, workspaces, animations, autostart, env in setup

> History: this describes a Hyprland path that was removed in W9 (2026-12); luneo now runs on its
> own compositor, luneo-wm.

Decisions: SPEC 2026-12-04 (M12 plan) and SPEC 2026-12-05 (M12e details, Claude's call: The author asked
for autonomous work, no mockup).

## List pages (Rules, Workspaces, Autostart, Environment)
One generic page (`setup_lists.rs`) for Hyprland's keyed lists:

| Page | luneo.toml | key |
|---|---|---|
| Rules → Window (tab) | `[[hypr.window_rule]]` | `name` |
| Rules → Layer (tab) | `[[hypr.layer_rule]]` | `name` |
| Workspaces | `[[hypr.workspace_rule]]` | `workspace` |
| Autostart | `[[hypr.exec]]` | `cmd` |
| Environment | `[hypr.env]` | variable name |

- The list shows luneo's defaults merged with the user's entries: a dot marks a changed or added entry, entries that are off are greyed out. The first line adds one; typing filters.
- Rules: ←→ or the Window/Layer chips switch the tab.
- Delete: a default is turned off (`enabled = false`, env `NAME = false`), a changed entry goes back to the default, an added one is removed.
- The form is a list of `key = value` lines:
  - the key (name, workspace, command, variable);
  - conditions (`match.*`, rules only) and effects / settings, picked with ←→ on the "add" lines from the names Hyprland accepts;
  - "Fill from window" (rules) takes class and title of a window (←→ picks, Enter fills `^…$`, escaped);
  - Delete removes a line; values are read as TOML (`true`, `0.8`, `[1, 2]`), else as a string.
  - A rule needs at least one condition and one effect; a workspace rule at least one setting.
- Saving writes only what differs from the default. Renaming a default turns the old one off.
- Writes go through the new action `hypr.entries` (`section`, `changes: [{key, entry}]`, entry null = back to the default; reversible, journalled, MCP tool). Env goes through `config.set`/`config.unset` on `hypr.env.NAME`.
- Hyprland verifies the generated config; a rejected change is rolled back and its message shown.

## Animations
Simplified on the author's request (2026-12-05): the first version (animation tree, per-leaf speed/curve/
style, Bézier curve editor) was too complex. `setup_anim.rs` now has seven rows in plain words:

| Row | Choices | luneo.toml |
|---|---|---|
| Style | Off · Calm · Normal · Brisk · Playful | `[hypr.motion] style` |
| Tempo | slider 0.5 … 2 (slower ↔ faster) | `tempo` |
| Windows open and close | Pop in · Slide in · Fade only · Off | `windows` |
| Switching workspaces | Off · Slide sideways · Slide up and down · Fade | `workspaces` |
| Fading in and out | on / off | `fade` |
| Border colour | on / off | `border` |
| Slide between last and first | on / off (only matters when workspaces slide) | `[hypr.animations] workspace_wraparound` |

- Each row has a second line saying what it does, and the value a line saying what the choice means (the tempo row shows the real durations, e.g. "a window opens in 0,41 s"). Headings: "All animations" over Style and Tempo, "What moves" over the areas.
- ←→ change (Shift: big tempo steps), Space / → toggle, Enter or a click on the box plays the preview, Delete back to luneo's default. ← on a toggle goes back to the navigation.
- The two preview boxes show a window opening and a workspace switch with the current style, tempo, fade and border settings (duration = speed × style factor ÷ tempo).
- Only values that differ from the defaults are written (Normal, ×1.0, Pop in, workspaces Off, fade and border on).
- `hyprconf::Motion` expands `[hypr.motion]` into the default animation leaves before the user's own `[hypr.animation]` / `[hypr.curve]` are merged, so hand-written leaves still win:
  - Style: duration factor Calm 1.5, Brisk 0.6, Playful 1.2 plus an overshooting curve `overshot` on windowsIn and workspaces; Off sets `animations:enabled = false`. Tempo divides every duration.
  - An area turned off disables the leaf and every leaf below it that has own settings (they would still run otherwise).
  - Workspaces on: speed 3, easeOutQuint, the chosen style. Special workspaces (Super+S) follow the workspaces setting.

## As built (2026-12-05)
- Tested by Claude on an isolated dev instance (`LUNEO_CONFIG` copy, `LUNEO_HYPR_DIR` in the scratchpad), through the panel with `panel.type`:
  - window rule add, a default turned off, delete; env add / default off; workspace rule add / delete; autostart add / delete; Fill from window; a rejected effect value (`float = "abc"`) rolled back with Hyprland's message.
  - animations: style, tempo, workspaces, fade through the panel; Playful (curve `overshot`) and Off (`animations.enabled = false`) in the generated config, accepted by Hyprland.
  - luneo.toml byte-identical after the undos every time.
- Unit tests: Bézier evaluation, style cycling, `[hypr.motion]` expansion (areas off incl. leaves below, tempo, user leaves win).
- Snapshots: `card-setup-{rules,rules-edit,workspaces,autostart,env,animations,animations-edit}-<theme>.pam`.
