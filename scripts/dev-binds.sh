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
  bind() { # keys, args, opts, description (shown in the panel's lookup)
    local opts=${3% \}} sep=","
    opts=${opts%\}}
    [ "$opts" = "{" ] && sep=""
    lua+="hl.unbind(\"$1\"); hl.bind(\"$1\", hl.dsp.exec_cmd(\"$luneo $2\"), $opts$sep description = \"$4\" }); "
  }
  rep='{ locked = true, repeating = true }'
  bind XF86AudioRaiseVolume "volume +" "$rep" "Volume up"
  bind XF86AudioLowerVolume "volume -" "$rep" "Volume down"
  bind XF86AudioMute "volume toggle" '{ locked = true }' "Mute"
  bind XF86AudioMicMute "mic toggle" '{ locked = true }' "Mute microphone"
  bind XF86MonBrightnessUp "brightness +" "$rep" "Brightness up"
  bind XF86MonBrightnessDown "brightness -" "$rep" "Brightness down"
  bind XF86AudioPlay "media play-pause" '{ locked = true }' "Play / pause"
  bind XF86AudioPause "media play-pause" '{ locked = true }' "Play / pause"
  bind XF86AudioNext "media next" '{ locked = true }' "Next track"
  bind XF86AudioPrev "media prev" '{ locked = true }' "Previous track"
  bind "SUPER + ALT + Z" "undo" '{}' "Undo last luneo action"
  # Super tap: Hyprland skips a release bind once another key came during the hold.
  bind "SUPER + SUPER_L" "panel" '{ release = true }' "Info panel (Super tap)"
  bind "SUPER + N" "panel" '{}' "Info panel"
  bind "SUPER + K" "palette" '{}' "Palette"
  bind "SUPER + CTRL + L" "lock" '{}' "Lock"
  bind "SUPER + CTRL + SPACE" "palette backgrounds" '{}' "Background picker"
  bind "SUPER + CTRL + W" "palette backgrounds" '{}' "Background picker"
  bind "SUPER + SHIFT + CTRL + SPACE" "palette themes" '{}' "Theme picker"
  bind "SUPER + CTRL + T" "palette themes" '{}' "Theme picker"
  bind "SUPER + CTRL + V" "palette clipboard" '{}' "Clipboard history"
  bind "SUPER + CTRL + E" "palette emoji" '{}' "Emoji picker"
  bind "SUPER + ESCAPE" "palette menu" '{}' "System menu"
  bind XF86PowerOff "palette menu" '{}' "System menu"
  bind PRINT "capture" '{}' "Capture"
  bind "SHIFT + PRINT" "capture screenshot monitor" '{}' "Screenshot (monitor)"
  bind "ALT + PRINT" "record" '{}' "Screen recording"
  bind "SHIFT + ALT + PRINT" "record pause" '{}' "Pause recording"
  bind "SUPER + CTRL + ESCAPE" "agent stop" '{ locked = true }' "Stop agents"
  hyprctl eval "$lua"
  ;;
off) hyprctl reload ;;
*) echo "usage: $0 on|off" >&2; exit 2 ;;
esac
