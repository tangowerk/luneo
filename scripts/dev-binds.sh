#!/usr/bin/env bash
# Temporarily routes the volume/brightness and media (MPRIS) keys, Super tap, Super+N (info panel), Super+K (palette) and
# Super+Ctrl+L (lock), Super+Ctrl+Space/W (backgrounds), Super+Ctrl+T (themes), Super+Ctrl+V
# (clipboard history), Super+Ctrl+E (emoji), Super+Esc (menu), Print / Shift+Print (capture) and
# Super+Ctrl+Esc (agent kill switch) to luneo
# (runtime only, ~/.config/hypr is not touched).
# Usage: scripts/dev-binds.sh on|off    (off = `hyprctl reload`, back to the config's binds)
# LUNEO=/path/to/luneo overrides the binary (default: this checkout's target/release/luneo).
set -euo pipefail
luneo=${LUNEO:-$(realpath "$(dirname "$0")/../target/release/luneo")}
case ${1:-} in
on)
  lua=""
  bind() { # keys, args, opts
    lua+="hl.unbind(\"$1\"); hl.bind(\"$1\", hl.dsp.exec_cmd(\"$luneo $2\"), $3); "
  }
  rep='{ locked = true, repeating = true }'
  bind XF86AudioRaiseVolume "volume +" "$rep"
  bind XF86AudioLowerVolume "volume -" "$rep"
  bind XF86AudioMute "volume toggle" '{ locked = true }'
  bind XF86AudioMicMute "mic toggle" '{ locked = true }'
  bind XF86MonBrightnessUp "brightness +" "$rep"
  bind XF86MonBrightnessDown "brightness -" "$rep"
  bind XF86AudioPlay "media play-pause" '{ locked = true }'
  bind XF86AudioPause "media play-pause" '{ locked = true }'
  bind XF86AudioNext "media next" '{ locked = true }'
  bind XF86AudioPrev "media prev" '{ locked = true }'
  bind "SUPER + ALT + Z" "undo" '{}'
  # Super tap: Hyprland skips a release bind once another key came during the hold.
  bind "SUPER + SUPER_L" "panel" '{ release = true }'
  bind "SUPER + N" "panel" '{}'
  bind "SUPER + K" "palette" '{}'
  bind "SUPER + CTRL + L" "lock" '{}'
  bind "SUPER + CTRL + SPACE" "palette backgrounds" '{}'
  bind "SUPER + CTRL + W" "palette backgrounds" '{}'
  bind "SUPER + SHIFT + CTRL + SPACE" "palette themes" '{}'
  bind "SUPER + CTRL + T" "palette themes" '{}'
  bind "SUPER + CTRL + V" "palette clipboard" '{}'
  bind "SUPER + CTRL + E" "palette emoji" '{}'
  bind "SUPER + ESCAPE" "palette menu" '{}'
  bind XF86PowerOff "palette menu" '{}'
  bind PRINT "capture" '{}'
  bind "SHIFT + PRINT" "capture screenshot monitor" '{}'
  bind "ALT + PRINT" "record" '{}'
  bind "SHIFT + ALT + PRINT" "record pause" '{}'
  bind "SUPER + CTRL + ESCAPE" "agent stop" '{ locked = true }'
  hyprctl eval "$lua"
  ;;
off) hyprctl reload ;;
*) echo "usage: $0 on|off" >&2; exit 2 ;;
esac
