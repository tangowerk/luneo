# M12a – Hyprland config from luneo.toml

> History: this describes a Hyprland path that was removed in W9 (2026-12); luneo now runs on its
> own compositor, luneo-wm.

Decisions: SPEC 2026-12-04 (setup in the panel, M12 grilling, M12 defaults, M12 plan).

luneo generates the whole Hyprland config. Sources, merged in this order:

1. `assets/hypr/defaults.toml` (compiled into luneod): luneo's shipped defaults, made from the author's old frozen
   config (backup `.config__hypr`) without monitor rules and Omarchy leftovers.
2. `[hypr]` in luneo.toml: only the user's deviations.

Output: `~/.config/hypr/luneo.lua` (generated, never edited by hand). `~/.config/hypr/hyprland.lua` is a
two-line loader written by luneo. The app theme's `~/.local/state/luneo/theme/hyprland.lua` (border colours)
is loaded first, the options after it: a value set in `[hypr]` wins until the next theme switch.

## Schema

All names are Hyprland's own (0.57 Lua API, `/usr/share/hypr/stubs/hl.meta.lua`); values pass through as
Lua values (string, number, bool, array → list, table → table).

```toml
# Options: every table under [hypr] that is not one of the reserved keys below, nested like hl.config's
# tables (Hyprland's "decoration:shadow:enabled" and "general:col.active_border" both nest).
[hypr.general]
gaps_in = 0
[hypr.decoration.shadow]
enabled = false

[[hypr.monitor]]          # HL.MonitorSpec verbatim; output = name or "desc:…"
output = "eDP-1"
mode = "preferred"
position = "0x1440"
scale = 1.5

[[hypr.bind]]             # one per hl.bind
keys = "SUPER + W"        # required
desc = "Close window"     # shown in the panel's key lookup
dsp = "window.close"      # hl.dsp.window.close(args); dsp is a dotted name under hl.dsp
args = { mode = "fullscreen" }   # optional: table, string or number (one positional argument)
# instead of dsp: exec = "command" (hl.dsp.exec_cmd) or luneo = "panel menu" (luneo's own binary)
locked = true             # HL.BindOptions verbatim: repeating, locked, release, mouse via keys "mouse:272" + drag …
# unbind = true           # user file only: removes the default binds on these keys, binds nothing

[[hypr.window_rule]]      # HL.WindowRuleSpec: name, enabled, match = {…}, then effects verbatim
name = "floating-size"
match = { tag = "floating-window" }
size = [875, 600]

[[hypr.layer_rule]]       # HL.LayerRuleSpec, same shape
name = "luneo-capture"
match = { namespace = "^luneo-capture$" }
no_anim = true

[[hypr.workspace_rule]]   # HL.WorkspaceRuleSpec verbatim
workspace = "special:scratchpad"

[hypr.curve]              # hl.curve(name, { type = "bezier", points = {{x1, y1}, {x2, y2}} })
easeOutQuint = [0.23, 1, 0.32, 1]

[hypr.animation.windowsIn]   # hl.animation({ leaf, enabled, speed, bezier, style })
speed = 4.1
curve = "easeOutQuint"
style = "popin 87%"          # enabled defaults to true

[hypr.env]                # hl.env(name, value)
XCURSOR_SIZE = "24"

[[hypr.exec]]             # run once at Hyprland start
cmd = "dbus-update-activation-environment --systemd --all"
```

Reserved keys: `monitor`, `bind`, `window_rule`, `layer_rule`, `workspace_rule`, `curve`, `animation`, `env`,
`exec`. (Hyprland's own sections `animations` and `binds` are options, not these.)

## Merging defaults and the user file
- Options, `curve`, `animation`, `env`: by key, deep (user wins).
- `monitor`: by `output`.
- `bind`: user binds on keys K replace every default bind on K (Hyprland allows several binds per key);
  `unbind = true` only removes.
- `window_rule`, `layer_rule`: by `name` (default rules all have one); `workspace_rule`: by `workspace`
  (Hyprland's spec has no name). `enabled = false` removes a default; unnamed user rules are appended.
- `exec`: by `cmd`; `enabled = false` removes a default.

## As built (2026-12-05)
- `crates/luneod/src/hyprconf.rs`: merge, Lua rendering (options as one `hl.config`, then env, monitors,
  curves, animations, rules, binds, exec at `hyprland.start`), `Hyprland --verify-config` on a candidate file
  (~24 ms) before the live file is replaced, then `reload` over the command socket. Runs at start and when
  `[hypr]` changes; a rejected config keeps the previous one (`luneo --json introspect | jq .hyprconf`).
  `luneo run hypr.preview` prints the Lua that would be generated.
- `assets/hypr/defaults.toml` (compiled in): 52 options, 112 binds, 52 window rules, 4 layer rules, 5 curves,
  17 animations, 12 env, 1 exec; made from the author's old config (Claude's conversion; judgment calls: the three
  floating-window rules merged, monitor-move binds use `workspace.move`/`window.move { monitor = "l" }`
  untested, captive-portal rules dropped with the Omarchy ones). The trailing `# M12f:` comment lists what
  waits for M12f (per-monitor workspaces, universal copy/paste, zoom, lid, quake sizing, pop).
- Migration on the first run: `hyprland.lua` → `hyprland.lua.luneo-bak-<stamp>`, loader written, monitors
  (unless `[[hypr.monitor]]` exists) and keyboard options (if they differ from the defaults) imported into
  luneo.toml. `luneo uninstall --restore` knows the loader and puts the oldest backup back.
- Isolated runs (`LUNEO_CONFIG` set) never touch `~/.config/hypr`; `LUNEO_HYPR_DIR` points them elsewhere.
- Binds call the `luneo` next to the running luneod: a dev daemon from `target/` rewrites luneo.lua with
  its own paths; the installed one writes `~/.local/bin/luneo` back on its next start.
- `scripts/dev-binds.sh` and the unit's ExecStartPost/ExecStopPost are gone.

The author's machine (2026-12-05 00:17): migrated; `[hypr]` holds eDP-1 (scale 1.5, left) + iiyama (99.98 Hz,
right), the WoW rule (monitor serial stays out of the repo) and the imported `kb_layout = "de"`.
`hyprctl configerrors` empty, 112 binds. Live change and rejection tested (`misc:anr_missed_pings`).

Measured: luneod 7.3 MB anonymous PSS (unchanged); total PSS 35 MB because radv (mesa 26.3.1) now links
libLLVM (+14 MB file-backed), not M12a.
