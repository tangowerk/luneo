# M8d – App theming

luneo switches app colours itself (no `omarchy-theme-set`). Decisions: SPEC 2026-12-03 (M8d).

## Model

- Each theme has an app palette: `mode`, background shades (`background`, `dark_background`,
  `darker_background`, `lighter_background`), foreground shades, `muted`, `selection`,
  `selection_foreground`, `cursor`, `border_inactive` (8 hex digits), `accent` and the 16 ANSI
  colours `color0`…`color15` (also by name: `red`, `bright_red`, `purple` …). Optional `browser`.
- Built-in palettes: Ember = Omarchy's matte-black colours.toml exactly (rendered foot.ini and
  btop.theme are byte-identical to Omarchy's apart from comments); Lunar = "cool, stronger"
  (mockups/m8d, variant C); Glass = "neon" (variant B). The author picked both.
- A palette is: base theme's built-in palette → UI accent (so an accent override follows into
  the apps) → `[palette]` from a user theme.toml.

## Mechanism (`crates/luneod/src/apptheme.rs`)

- Templates are a file tree: `~/.config/luneo/templates` over `<data dir>/luneo/templates`
  (installed from `assets/templates`), first wins per relative path, rendered to
  `~/.local/state/luneo/theme/<same path>`. Placeholders `{{ key }}`, `{{ key_strip }}`,
  `{{ key_rgb }}`, `{{ theme }}`, `{{ mode }}`; unknown names are errors (file skipped, error in
  introspect).
- `sync` runs from `apply_config` (start, reload, `config.set`, undo) – not from the palette's
  theme preview. Files are written atomically only when their content changes; only changed
  files run their hook. A restart with the same theme writes nothing.
- Hooks: `hyprland.lua` → `eval <file>` on Hyprland's command socket; `foot.ini` → OSC 4/10/11/12/
  17/19 written to the PTY of every direct child of a `foot` process; `btop.theme` → SIGUSR2;
  `kitty.conf` → SIGUSR1; `ghostty.conf` → SIGUSR2; Neovim reloads itself (fs_event watcher in
  `nvim/plugin/luneo-reload.lua`, re-runs `colorscheme luneo`).
- GTK: `gsettings` color-scheme (prefer-dark/prefer-light), gtk-theme (Adwaita-dark/Adwaita) and
  accent-color (nearest libadwaita accent by hue; low chroma → slate). Last applied value in
  `~/.local/state/luneo/apptheme.json`, so unchanged themes spawn nothing.
- Browser: if `/usr/local/lib/luneo/browser-color` exists, `sudo -n` it with the palette's
  `browser` (default `background`) and refresh Chrome's policy (`--refresh-platform-policy`).
  Installed by `sudo scripts/install-browser-helper.sh` (helper + sudoers rule for exactly that
  command with six hex digits).
- `[[template]] src/dest/reload` in luneo.toml: own outputs with a shell reload command;
  `config.set`/`config.unset` refuse `template*` (AI/MCP could otherwise add commands).
- `luneo --json introspect | jq .apptheme`: templates, written files, hooks, errors, time.

## Switch on the author's machine (2026-12-03)

`scripts/switch-apptheme.sh` (backups `*.luneo-bak-20261203-200…`):
`~/.config/hypr/luneo/theme.lua`, `~/.config/btop/themes/current.theme` and
`~/.config/nvim/lua/plugins/theme.lua` became links into the state dir; the theme include of
foot.ini, alacritty.toml, kitty.conf and ghostty/config points there. `luneo uninstall --restore`
links/imports them back to Omarchy's files (GTK settings stay as they are). GTK accent was
`blue` before; Ember sets `orange`.

## Results (Claude tested, the author away)

- Ember → Lunar → Glass → Ember via `luneo theme`: Hyprland active/inactive border (getoption),
  running nvim (`--remote-expr`, Normal fg/bg), btop and running foot windows recoloured
  (screenshots), a new foot window starts in the new palette (#17181b sampled), GTK accent
  orange/slate/blue. `luneo undo` restores the previous theme in all apps.
- Sync: 9 templates, 53–64 ms with all files changing (first run), 16 ms for a switch; nothing
  written when unchanged.
- Own `[[template]]`: rendered and reload command ran on each change; `luneo set template.…`
  refused.
- Neovim with the author's LazyVim config loads `luneo` (headless check).
- Not tested: browser colour (helper needs sudo, the author installs it), light mode (no light theme).
- luneod after install: 21.4 MB PSS, 0.07 idle wakeups/s, 5 threads (scripts/measure-luneod.sh), unchanged by M8d.

## Known limits

- foot: OSC colours are reset by `reset`/OSC 104 in a running window to that window's launch
  colours (old theme); new windows are fine.
- Files of templates that were removed stay in the state dir (harmless).
- Glass blur still off (decided for later).

## More templates (B-024, 2026-12-06)

Rendered like the core ones; each file says in its header how to wire it up (nothing in the
user's own configs is changed for these):

| Template | Wire-up | Live reload |
|---|---|---|
| `tmux.conf` | `source-file ~/.local/state/luneo/theme/tmux.conf` | running server re-sourced |
| `zellij/luneo.kdl` | link into `~/.config/zellij/themes/`, `theme "luneo"` | next start |
| `helix/luneo.toml` | link into `~/.config/helix/themes/`, `theme = "luneo"` | `:config-reload` |
| `yazi/theme.toml` | link `~/.config/yazi/theme.toml` | next start |
| `lazygit.yml` | `LG_CONFIG_FILE=…/config.yml,…/lazygit.yml` | next start |
| `fzf.sh` | `source` it in the shell rc (`FZF_DEFAULT_OPTS`) | new shells |
| `fish.theme` | link into `~/.config/fish/themes/luneo.theme`, `fish_config theme save luneo` | after save |
| `wofi.css` | `wofi --style …` or link `~/.config/wofi/style.css` | next start |
| `gtk/gtk-3.0.css`, `gtk/gtk-4.0.css` | luneod adds an `@import` at the top of `~/.config/gtk-{3,4}.0/gtk.css` itself (backup, `luneo uninstall` removes it); window/view/headerbar/sidebar backgrounds = `background`, cards/popovers = `lighter_background` | next app start |
