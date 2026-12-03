#!/usr/bin/env bash
# Points the app configs at luneo's rendered theme files (~/.local/state/luneo/theme), once.
# Every touched path is saved as <path>.luneo-bak-<stamp> first (symlinks stay symlinks);
# `luneo uninstall --restore` puts the oldest backups back. Idempotent: already switched
# entries are skipped. Usage: scripts/switch-apptheme.sh [--dry-run]
set -euo pipefail
dry=false
[[ ${1:-} == --dry-run ]] && dry=true
cfg=${XDG_CONFIG_HOME:-$HOME/.config}
out=${XDG_STATE_HOME:-$HOME/.local/state}/luneo/theme
ts=$(date +%Y%m%d-%H%M%S)

[[ -f $out/foot.ini ]] || { echo "no $out/foot.ini: is luneod (with templates) running?" >&2; exit 1; }

run() { if $dry; then echo "  would: $*"; else "$@"; fi; }
backup() { [[ -e $1 || -L $1 ]] && run cp -P "$1" "$1.luneo-bak-$ts"; return 0; }

# Replaces $1 (file or symlink) with a symlink to $2.
link() {
  local path=$1 target=$2
  if [[ -L $path && $(readlink "$path") == "$target" ]]; then
    echo "ok    $path"
    return
  fi
  [[ -e $path || -L $path ]] || { echo "skip  $path (missing)"; return; }
  echo "link  $path -> $target"
  backup "$path"
  run ln -sfn "$target" "$path"
}

# Hyprland borders: the frozen colours file becomes a link to the rendered one.
link "$cfg/hypr/luneo/theme.lua" "$out/hyprland.lua"
# btop reads themes/current.theme (Omarchy linked it to its own state).
link "$cfg/btop/themes/current.theme" "$out/btop.theme"
# LazyVim theme spec (Omarchy linked it to its theme's neovim.lua).
link "$cfg/nvim/lua/plugins/theme.lua" "$out/neovim.lua"

# foot: the include line.
foot=$cfg/foot/foot.ini
want="include=$out/foot.ini"
if [[ -f $foot ]]; then
  if grep -qxF "$want" "$foot"; then
    echo "ok    $foot"
  elif grep -q '^include=.*/theme/foot.ini$' "$foot"; then
    echo "edit  $foot: $want"
    backup "$foot"
    $dry || sed -i "s|^include=.*/theme/foot.ini\$|$want|" "$(realpath "$foot")"
  else
    echo "skip  $foot (no theme include line; add: $want)"
  fi
fi

# Other terminals: their Omarchy theme import (path ending in /theme/<file>) points to luneo's.
retarget() {
  local file=$1 name=$2
  [[ -f $file ]] || return 0
  if grep -qF "$out/$name" "$file"; then
    echo "ok    $file"
  elif grep -q "[~a-zA-Z0-9_./-]*/theme/$name" "$file"; then
    echo "edit  $file: import $out/$name"
    backup "$file"
    $dry || sed -i "s|[~a-zA-Z0-9_./-]*/theme/$name|$out/$name|" "$(realpath "$file")"
  else
    echo "skip  $file (no theme import; add $out/$name)"
  fi
}
retarget "$cfg/alacritty/alacritty.toml" alacritty.toml
retarget "$cfg/kitty/kitty.conf" kitty.conf
retarget "$cfg/ghostty/config" ghostty.conf

$dry && echo "(dry run: nothing changed)"
exit 0
