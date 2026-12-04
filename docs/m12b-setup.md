# M12b – Setup mode in the panel

Decisions: SPEC 2026-12-05 (M12b grilling, M12b mockup: arrangement A). Mockup: `mockups/m12b/`.

Open with Super+Ctrl+S, `luneo panel setup`, or the panel's mode switch ("setup"/"settings").
Esc closes an open editor first, then goes back to the dashboard.

## Layout
- Search on top (filters every option except Advanced across all sections; the sub-heading then names
  the section), no status line.
- Left: navigation. Hyprland block: Hyprland's sections. Small ones are grouped: Layouts =
  layout/dwindle/master/scrolling, Render = render/opengl, Input = input/input-capture. Then Monitors, Keys,
  Rules, Workspaces, Autostart and Environment shown greyed out as "coming" (M12c–e). Advanced = debug,
  experimental, quirks. luneo block: placeholder.
  The count per entry shows the number of options, or `● n` for options changed in luneo.toml.
- Right: one 30 px line per option, sub-headings for nested tables (`decoration › blur`). The dot means
  "changed in luneo.toml".
- Bottom strip: description, Hyprland name, range, luneo's default, "changed · del resets".

## Editors
| kind | from | row | edit |
|---|---|---|---|
| bool | default is bool / stub `boolean` | toggle | enter/space/click |
| int, float | number (`integer…` in the stub = int) | bar (if min/max) + value | ←→ (shift ×10), click on the bar, enter types |
| enum | Hyprland's `map` | ‹ name › | ←→ cycles, enter opens a list |
| choice | `CHOICES` table in setup.rs, xkb layouts for `input:kb_layout` | ‹ value › | same as enum |
| gaps | stub `HL.CssGap` | boxes, "all sides" | ←→ all sides, enter types 1 or 4 values |
| colour, gradient | stub `HL.Gradient` / hex default | swatch + hex | popover: stops, hex, opacity, angle, theme swatches, +/− stop, pick (screen colour picker) |
| font | `*font_family` | name ▾ | list from `fc-list` |
| vec2, text | rest | value | enter types |

## Values
Every change runs `config.set` / `config.unset` on `hypr.<path>` (journalled: `luneo undo` reverts it),
luneod regenerates luneo.lua, verifies it and reloads (M12a). A value equal to luneo's default is unset
rather than written. A rejected value shows Hyprland's error in the footer and leaves the running config
unchanged. Colours are written as `"rgba(rrggbbaa)"`; a gradient as `{ colors = [...], angle = N }`; gaps as an
integer or `{ top, right, bottom, left }`; vectors as `[x, y]`.
`config::edit` now writes inline tables. It creates intermediate tables as implicit ones and removes tables
that an unset leaves empty, so a set followed by an unset leaves luneo.toml byte-identical.
The four border colours that the app theme sets are labelled "theme": a value set here lasts until the
next theme switch (R2/R3).

## As built (2026-12-05)
- `crates/luneod/src/setup.rs`: options from `j/descriptions` (407) and the types from
  `/usr/share/hypr/stubs/hl.meta.lua`, which uses dotted names (`general.col.active_border` for
  `general:col.active_border`). Loaded when setup opens; values are re-read after every change.
- Screen colour pick: `Cap::on_color` hook. `pick_color` hands the colour to it instead of the clipboard;
  `cancel` clears it.
- `panel.snapshot` renders `card-setup-*.pam` (plain, `-colour`, `-menu`, `-search` with "blur").
- Introspect: `luneo --json introspect | jq .setup`.

Measured: luneod Pss_Anon 6.8 MB after install (unchanged). The options are loaded only when setup opens.
