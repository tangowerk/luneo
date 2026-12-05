# M12e – Rules, workspaces, animations, autostart, env in setup

Decisions: SPEC 2026-12-04 (M12 plan) and SPEC 2026-12-05 (M12e details, Claude's call: KC asked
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
`setup_anim.rs`:
- The two options `animations:enabled` and `workspace_wraparound` (Space toggles).
- The animation tree (Hyprland has no parent info in `hyprctl animations -j`, so the tree is fixed in the code): each leaf shows speed, curve, style and on/off. A leaf without own settings inherits its parent's and is shown dimmed with "from <parent>".
  - Space toggles a leaf, Enter edits it (enabled, speed ←→ 0.1 / Shift 1, curve ←→ through the known curves, style ←→ through the styles of that animation group), Delete resets it to luneo's default.
  - The form shows the chosen curve with a moving dot (play demo).
- Curves: Hyprland's `default` plus `[hypr.curve]`. The curve editor has name and the four control points (←→ 0.01 / Shift 0.1, or type), a plot with handles, and a block that moves with the curve. Changing a point replays it; Play replays on demand. Saving under a new name keeps the old curve; `default` can't be overwritten.
- Writes: `config.set` on `hypr.animation.<leaf>` (only the fields that differ from luneo's default; leaves merge deeply) and `hypr.curve.<name>`.

## As built (2026-12-05)
- Tested by Claude on an isolated dev instance (`LUNEO_CONFIG` copy, `LUNEO_HYPR_DIR` in the scratchpad), through the panel with `panel.type`:
  - window rule add, a default turned off, delete; env add / default off; workspace rule add / delete; autostart add / delete; Fill from window; a rejected effect value (`float = "abc"`) rolled back with Hyprland's message.
  - animations: toggle a leaf, Delete reset, new curve, a leaf switched to it (writes only `windowsIn = { curve = … }`).
  - luneo.toml byte-identical after the undos every time.
- Unit tests: Bézier evaluation, tree consistency.
- Snapshots: `card-setup-{rules,rules-edit,workspaces,autostart,env,animations,animations-edit}-<theme>.pam`.
- Not done: dragging the curve handles with the mouse (keys and typing only).
