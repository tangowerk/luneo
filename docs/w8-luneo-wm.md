# W8: configuration and the daily switch to luneo-wm

W8 of B-133 (B-140). This file collects W8's parts; lanes add their sections.

## Config

luneo-wm has its own sections in `~/.config/luneo/luneo.toml`. luneo-wm reads them itself (it
works without luneod) and reloads them when the file changes; luneod checks them with the rest of
the file and writes them (Setup, the migration below). The parser is the small shared crate
`crates/wmconf` (`luneo_wmconf::parse`/`load`), so luneo-wm, luneod and Setup agree on every
name and default. Only these four sections are read by luneo-wm; an unknown key inside one of
them is an error that names the key and its line (luneo-wm keeps its previous config then).

```toml
[[output]]
name = "eDP-1"                  # connector, or "desc:<make model serial>" (a prefix is enough)
mode = "1920x1200@60"           # "WxH" or "WxH@Hz"; left out: the preferred mode
position = "1080x1440"          # "XxY" in logical pixels, negative allowed; left out: automatic
scale = 1.5                     # left out: luneo-wm picks one
vrr = "fullscreen"              # off | on | fullscreen (default: fullscreen, as misc.vrr = 2)
enabled = true                  # false: the monitor stays off

[input]
kb_layout = "de"                # kb_layout/variant/options/model: XKB names; empty = libxkbcommon's default
kb_variant = ""
kb_options = ""
kb_model = ""
repeat_rate = 40                # repeats per second
repeat_delay = 250              # ms before a held key repeats

[look]
gap = 0                         # px between two windows
gap_out = 0                     # px between a window and the screen edge
rounding = 6                    # corner radius in px
dim_modal = true                # darken a window while its modal dialog is open
dim_strength = 0.5              # 0 … 1
fade = true                     # windows fade in and out
fade_ms = 170

[[window_rule]]
name = "wow-fullscreen"         # unique; rules are kept and edited by name
enabled = true
match = { app_id = "^steam_app_battlenet$", title = "^World of Warcraft$" }
output = "desc:Example Corp Wide34"   # an [[output]] name
fullscreen = true
# floating = true
# size = "1280x800"             # "WxH", logical pixels
# island = "games"              # name of the island the window goes to
```

- Defaults are luneo's Hyprland look (`assets/hypr/defaults.toml`), so a config without these
  sections looks the same in both sessions.
- Monitor matching: a `desc:` name matches when the monitor's description (make, model and
  serial joined by spaces, empty parts left out) starts with it, as in Hyprland. A connector
  name wins over a `desc:` match (`WmConfig::output_for`, `luneo_wmconf::output_matches`).
- Window rules: `app_id` is the Wayland app_id or the class of an X11 window. Patterns are
  regexes (regex-lite syntax) that must match the whole string. A rule needs `app_id` or
  `title`; every pattern given must match. Rules apply in file order.
- Not (yet) in the schema: transform/rotation and mirroring of outputs, touchpad settings,
  opacity/position/tags of windows, shadows, blur, other animations (W9).

### Migration from `[hypr]`

luneod takes the user's `[hypr]` entries over once per config file, at the first start that has
something to take over, on any compositor (also Hyprland, so the first luneo-wm session already
has the monitors and the keyboard layout):

| `[hypr]` | becomes |
|---|---|
| `[[hypr.monitor]]` output, mode, position, scale, vrr, disabled | `[[output]]` name, mode, position, scale, vrr, enabled (`[hypr.misc] vrr` for outputs without their own) |
| `[hypr.input]` kb_layout/variant/options/model, repeat_rate/delay | `[input]` |
| `[hypr.general]` gaps_in, gaps_out | `[look]` gap (right + left of gaps_in, the distance of two neighbours), gap_out (the largest side) |
| `[hypr.decoration]` rounding, dim_modal, dim_strength | `[look]` |
| `[hypr.motion]`, `[hypr.animations] enabled` | `[look]` fade (off when animations or the motion style are off), fade_ms (173 ms × the style's factor) |
| `[[hypr.window_rule]]` match class/title + monitor/fullscreen/float/size | `[[window_rule]]` app_id/title + output/fullscreen/floating/size |

- `[hypr]` lists are read as the Hyprland session reads them: a later `[[hypr.monitor]]` or
  `[[hypr.window_rule]]` with the same output/name replaces an earlier one; a monitor rule with
  `enabled = false` is not in effect and not taken over; a window rule with `enabled = false` and
  a match of its own is taken over switched off. Patterns with Hyprland's `negative:` prefix have
  no luneo-wm equivalent: such rules are reported, not migrated.
- One-shot: every luneod start checks for `luneo.toml.pre-w8` next to the config. Only when it
  doesn't exist (and `[hypr]` has something to take over) the migration runs: it writes the
  backup first (temp file + rename; also when the file already had everything, which closes the
  gate), then adds the sections. The backup is the file without the four luneo-wm sections (all
  else, comments included, as it was), so it is always a config an older luneod accepts. With the backup present nothing
  happens: entries removed or changed afterwards stay as they are, and `[hypr]` changes made later
  are not carried over (the Hyprland session is frozen after 0.1.3; luneo-wm settings are edited
  in the new sections and Setup). To redo it: delete `luneo.toml.pre-w8` and restart luneod; an
  output, rule or key the file already has is left alone then, only what's missing is added.
- A missing or empty luneo.toml, or one without anything to take over, is left alone (no backup).
  If writing luneo.toml fails, the backup is removed again, so the next start tries again (if
  that removal fails too, the error says to delete it by hand).
- Comments and the rest of the file stay; the new sections go to the end under a comment line. A
  symlinked luneo.toml (dotfiles) is written through the link and stays a link; a dangling or
  cyclic link is an error and nothing is written. `[hypr]` itself
  is not changed (the Hyprland session uses it until W9).
- Not taken over, with the reason in the report: rules without a match of their own (switches of
  luneo's default rules), rules matching on anything but class/title (initial_title, xwayland …),
  rules without an effect luneo-wm knows (opacity, pin …), sizes given as expressions,
  `[[hypr.workspace_rule]]` (islands, not workspaces), `[desktop] workspaces`, other input keys.
  Partly translatable entries are taken over with a note naming what was left out.
- Report: introspect `.wmconf` (`migrated`, `now` this start, `skipped` with reasons, `notes`,
  `backup`, `done_at`, `error`; after the first run recomputed from the backup) and `luneo doctor
  --all`, row "Config for luneo-wm": "N settings taken over from [hypr] on <date>; to redo it:
  delete …/luneo.toml.pre-w8 and restart luneod" plus what wasn't taken over (a warning only when
  the migration failed; nothing is written then).
- Going back to a luneod older than W8: it doesn't know these sections and rejects the whole
  file (it then runs on defaults, journal "config invalid, using defaults: … unknown field
  `output`"). Put the file from before the migration back first:
  `cp ~/.config/luneo/luneo.toml.pre-w8 ~/.config/luneo/luneo.toml && rm ~/.config/luneo/luneo.toml.pre-w8`
  (changes made since are in the current file; copy them over by hand). `cp` keeps a symlinked
  luneo.toml a link; removing the backup lets the next W8 luneod take the settings over again. If the backup stays while the file has none of the four
  sections, doctor warns "luneo-wm settings missing; to take them over again: delete … and
  restart luneod" (nothing happens automatically). A current `luneo doctor` names this case when the
  running luneod reports such an error.
- Before writing, the result must pass both `luneo_wmconf::parse` and luneod's own config check;
  if the target sections are already invalid, nothing is migrated.
