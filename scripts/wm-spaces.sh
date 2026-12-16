#!/bin/sh
# A workspace scene in the luneo-wm guest (R1): kitty windows in several project folders (luneod
# puts each folder on a workspace of its own, named after it), fake agent sessions, a note and a
# list, to look at layouts, the switch keys and the map.
#
#   scripts/wm-spaces.sh up           start the wm guest if needed and build the scene
#   scripts/wm-spaces.sh agents       (re)write the fake sessions: the first window of workspace 1
#                                     works, the first of workspace 2 waits
#   scripts/wm-spaces.sh clean        remove the fake sessions (the guest keeps running)
#
# Windows: luneo ×3, guppy ×1, badline ×1 (folders under ~/projects). Stop the guest with
# scripts/wm-guest.sh stop as usual.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
guest=$here/wm-guest.sh
REPO=$(cd "$here/.." && pwd)
. "$here/guest-name.sh"
G=${XDG_RUNTIME_DIR:?}/luneo-wm-guest$SFX
SESS=$G/claude/sessions

state() { "$guest" run luneo-wm msg state; }

# kitty pids by workspace slot (1-9 on its monitor): "slot pid".
windows() {
    state | jq -r '. as $s | .windows[] | . as $w | ($s.workspaces[] | select(.id == $w.workspace) | .slot) as $n | "\($n) \(.pid)"' | sort -n
}

fake() {
    kitty=$1 dir=$2 status=$3 id=$4
    shell=$(pgrep -P "$kitty" | head -n 1)
    [ -n "$shell" ] || return 0
    start=$(cut -d' ' -f22 "/proc/$shell/stat")
    now=$(date +%s%3N)
    mkdir -p "$SESS"
    printf '{"pid":%s,"sessionId":"%s","cwd":"%s","name":"test","status":"%s","statusUpdatedAt":%s,"procStart":"%s","kind":"interactive"}\n' \
        "$shell" "$id" "$dir" "$status" "$now" "$start" > "$SESS/$shell.json"
}

agents() {
    rm -f "$SESS"/*.json
    one=$(windows | awk '$1 == 1 { print $2; exit }')
    two=$(windows | awk '$1 == 2 { print $2; exit }')
    [ -n "$one" ] && fake "$one" "$HOME/projects/luneo" busy 00000000-0000-4000-8000-000000000001
    [ -n "$two" ] && fake "$two" "$HOME/projects/guppy" waiting 00000000-0000-4000-8000-000000000002
}

case ${1:-} in
up)
    [ -f "$G/pid" ] || "$guest" start
    for p in luneo luneo luneo guppy badline; do
        # Started by the guest luneod (a child of this shell would die with it).
        "$guest" run luneo run app.run command="kitty --directory $HOME/projects/$p" >/dev/null
        sleep 1.2
    done
    sleep 1
    "$guest" run luneo run workspace.note text="Check the layout" >/dev/null || true
    "$guest" run luneo run workspace.list title=Todo 'items=["master and stack","grid","map"]' >/dev/null || true
    agents
    state | jq -c '.workspaces[] | select(.name != "")'
    ;;
agents) agents ;;
clean) rm -f "$SESS"/*.json ;;
*) sed -n '2,13p' "$0"; exit 2 ;;
esac
