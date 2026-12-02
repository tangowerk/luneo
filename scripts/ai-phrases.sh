#!/usr/bin/env bash
# M5b check: 10 phrases (German/English) through `luneo ask --dry-run --new` against the
# running luneod and its active AI provider. Nothing changes (calls are dry runs). Prints the
# steps and the answer per phrase; judge each against the expectation after "#".
set -uo pipefail
luneo=${LUNEO:-$(dirname "$0")/../target/release/luneo}
phrases=(
  "mach leiser"                                                   # audio.volume delta/step < 0
  "set the volume to 30 percent"                                  # audio.volume value 30
  "Bildschirm etwas heller"                                       # display.brightness delta/step > 0
  "wechsel zu workspace 3"                                        # workspace.focus 3
  "öffne Chrome"                                                  # app.launch google-chrome
  "switch to the lunar theme and mute the microphone"             # config.set theme.name lunar + audio.mute input
  "wie voll ist der Akku?"                                        # answer from the state, no action
  "schließ das aktive Fenster"                                    # window.close (would: …)
  "make the OSD disappear faster"                                 # config.set osd.timeout_ms < current
  "öffne ein privates Chrome-Fenster auf einem leeren Workspace"  # app.launch action new-private-window, workspace empty
)
for p in "${phrases[@]}"; do
  echo "== $p"
  t0=$(date +%s.%N)
  "$luneo" ask --dry-run --new "$p"
  awk -v a="$t0" -v b="$(date +%s.%N)" 'BEGIN{printf "   (%.1f s)\n", b-a}'
done
