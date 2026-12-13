#!/bin/sh
# An island scene in the guest (B-131) with one command: islands on, kitty windows on several
# islands (each in its own project folder), fake agent sessions and a note and a list, so the
# canvas, signs, flights and the map can be looked at and recorded without setting it up by hand.
#
#   scripts/guest-isles.sh up [SIZE]   start the guest if needed and build the scene
#                                      (SIZE = island_size as "cols,rows", default 60,25)
#   scripts/guest-isles.sh agents      (re)write the fake agent sessions: the first window of
#                                      island 1 works, the first of island 2 waits
#   scripts/guest-isles.sh clean       remove the fake sessions (the guest keeps running)
#
# Windows: island 1 = luneo ×3, island 2 = guppy, island 3 = badline (folders under
# ~/projects; a missing folder just gives an unnamed island). A fake session's transcript can be
# a real one, read only: ISLES_TRANSCRIPT=<session id> shows its last tool or message.
# Stop the guest with scripts/guest.sh stop as usual.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
guest=$here/guest.sh
REPO=$(cd "$here/.." && pwd)
. "$here/guest-name.sh"
G=${XDG_RUNTIME_DIR:?}/luneo-guest$SFX
SESS=$G/claude/sessions

windows() {
    "$guest" run hyprctl clients -j | jq -r '.[] | "\(.workspace.id) \(.pid)"' | sort -n
}

# One fake session for the shell under kitty pid $1.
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
    clean
    w1=$(windows | awk '$1 == 1 { print $2; exit }')
    w2=$(windows | awk '$1 == 2 { print $2; exit }')
    [ -n "$w1" ] && fake "$w1" "$HOME/projects/luneo" busy "${ISLES_TRANSCRIPT:-isles-test-1}"
    [ -n "$w2" ] && fake "$w2" "$HOME/projects/guppy" waiting isles-test-2
    "$guest" run luneo wait --timeout 5 'agents.sessions' > /dev/null || true
}

clean() {
    # Only the files this script wrote (name "test").
    for f in "$SESS"/*.json; do
        [ -e "$f" ] || continue
        grep -q '"name":"test"' "$f" && rm -f "$f"
    done
    return 0
}

case ${1:-} in
up)
    size=${2:-60,25}
    [ -f "$G/wd" ] && "$guest" run true 2> /dev/null || "$guest" start
    for p in luneo:1 luneo:1 luneo:1 guppy:2 badline:3; do
        d=${p%%:*} ws=${p##*:}
        "$guest" run hyprctl dispatch "hl.dsp.exec_cmd(\"kitty --directory $HOME/projects/$d\", { workspace = \"$ws silent\" })" > /dev/null
    done
    "$guest" run luneo run config.set key=desktop.islands value=true > /dev/null
    "$guest" run luneo run config.set key=desktop.island_size "value=[$size]" > /dev/null
    "$guest" run hyprctl dispatch 'hl.dsp.focus({ workspace = "1" })' > /dev/null
    sleep 3
    agents
    "$guest" run luneo run island.note 'text=A test note on island one' > /dev/null
    "$guest" run luneo run island.list 'title=Test list' 'items=["First item","Second item","Third item"]' > /dev/null
    windows
    ;;
agents) agents ;;
clean) clean ;;
*)
    sed -n '2,16p' "$0"
    exit 2
    ;;
esac
