#!/bin/sh
# luneo-wm as a guest for tests: luneo's own compositor nested in a window on an invisible
# headless monitor of the user's Hyprland, with a guest luneod inside (LUNEO_GUEST=1, own
# config, state, Claude dir and a private session bus). Nothing appears on the user's screens and
# its keyboard focus is its own.
#
#   scripts/wm-guest.sh start [WxH]     set it up (default 1600x900)
#   scripts/wm-guest.sh run CMD…        run CMD inside luneo-wm (luneo, kitty, wtype …)
#   scripts/wm-guest.sh shot FILE.png   screenshot of luneo-wm's output
#   scripts/wm-guest.sh restart         restart luneo-wm and the guest luneod (after a build)
#   scripts/wm-guest.sh luneod          restart only the guest luneod (windows stay)
#   scripts/wm-guest.sh log [N]         luneo-wm's log and the guest luneod's journal
#   scripts/wm-guest.sh stop            tear everything down
#
# Uses target/release (build first). Files live in $XDG_RUNTIME_DIR/luneo-wm-guest; a test config
# in its cfg/luneo.toml before `start` replaces the default written here. GUEST_ENV="A=1 B=2"
# passes extra variables to the guest luneod, WM_ENV="A=1" to luneo-wm (at `start`), e.g.
# WM_ENV="LUNEO_WM_SPLIT=2" for two outputs side by side in the window (W5 test bed) or
# LUNEO_WM_VKBD_ANY=1 to let wtype type and `luneo-wm msg pointer|click|drag|scroll` move
# (virtual keyboard and pointer are luneod's only), LUNEO_WM_TEST_LOCK_INPUT=1 to let them reach
# the lock screen (luneo-wm drops virtual input while locked), LUNEO_WM_CAPTURE_ANY=1 (grim),
# LUNEO_WM_DATA_CONTROL_ANY=1 (wl-paste), LUNEO_WM_LOCK_ANY=1 (other lockers),
# LUNEO_WM_OUTPUTS_ANY=1 (`luneo-wm msg disable-output`), LUNEO_WM_WINDOWS_ANY=1 (`luneo-wm msg
# minimize|geometry|focus-quiet|where`), LUNEO_WM_KEYS_ANY=1 (`luneo-wm msg capture`),
# LUNEO_WM_ZOOM_ANY=1 (`luneo-wm msg zoom`), LUNEO_WM_VOUT_ANY=1 (`luneo-wm msg virtual-output`:
# this guest can host another one, see below). These test switches exist only in a
# debug luneo-wm: with one in WM_ENV the guest runs target/debug/luneo-wm (`cargo build -p
# luneo-wm` first; WM_BIN=… picks another binary). luneo-wm always gets LUNEO_GUEST=1. The binary chosen at `start` is kept for `restart`.
# Likewise a LUNEO_TEST_* switch in GUEST_ENV (LUNEO_TEST_LID_FILE: the lid from a file,
# crates/luneod/src/lid.rs) runs target/debug/luneod (LUNEOD_BIN=… picks another).
# Named instances run side by side (LUNEO_GUEST_NAME=a or .luneo-guest-name, see
# scripts/guest-name.sh): files in luneo-wm-guest-a, socket wayland-luneo-wm-a, output
# LUNEO-TEST-wm-a. `luneo mcp --guest` reaches this guest when no Hyprland guest of that name runs.
#
# Host: the user's Hyprland (HYPRLAND_INSTANCE_SIGNATURE), or luneo-wm (LUNEO_WM set, A-13): there
# the output is a virtual output of luneo_wm_v1 v10: the unit luneo-wm-guest[-NAME]-out runs
# `luneo test-output create … --exec run.sh` (B-11), which has the host's luneod make the output
# and starts luneo-wm as its child; only that child's window goes there (claim_process). luneo-wm
# gives virtual outputs to luneod only; without a luneod on the host the unit runs `luneo-wm msg
# virtual-output` (a debug host with LUNEO_WM_VOUT_ANY=1). `shot` goes through the host's luneod
# too (grim needs LUNEO_WM_CAPTURE_ANY=1 on a debug host). A luneo-wm guest hosting another one:
#   scripts/wm-guest.sh start
#   scripts/wm-guest.sh run env LUNEO_GUEST_NAME=b2 scripts/wm-guest.sh start 800x600
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
BIN=$REPO/target/release
. "$REPO/scripts/guest-name.sh"
G=${XDG_RUNTIME_DIR:?}/luneo-wm-guest$SFX
OUT=LUNEO-TEST-wm$SFX
SOCK=wayland-luneo-wm$SFX
UNIT=luneo-wm-guest$SFX
BUS_UNIT=luneo-wm-guest$SFX-bus
APP_ID=luneo-wm-guest$SFX
HOST_SIG=${HYPRLAND_INSTANCE_SIGNATURE:-}

host() { HYPRLAND_INSTANCE_SIGNATURE=$HOST_SIG hyprctl "$@"; }

# What hosts the guest: hypr (the user's Hyprland) or wm (luneo-wm). Kept from `start` for the
# other commands; at start (and without a running guest) from the environment.
if [ -f "$G/host_kind" ] && [ "${1:-}" != start ]; then
    HOST_KIND=$(cat "$G/host_kind")
elif [ -n "${LUNEO_WM:-}" ]; then
    HOST_KIND=wm
else
    HOST_KIND=hypr
fi
OUT_UNIT=$UNIT-out
# On a luneo-wm host: its windows by app_id (luneo-wm msg state).
host_wm_windows() {
    "$BIN/luneo-wm" msg state 2>/dev/null | jq -r '.windows[]? | select(.app_id == "'$APP_ID'") | "\(.pid) \(.id)"'
}

guest_env() {
    [ -f "$G/pid" ] || { echo "luneo-wm guest is not running (scripts/wm-guest.sh start)" >&2; exit 1; }
    export WAYLAND_DISPLAY=$SOCK LUNEO_WM=1 PATH="$BIN:$PATH"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$G/bus" XDG_STATE_HOME="$G/state" LUNEO_CONFIG="$G/cfg/luneo.toml"
    unset HYPRLAND_INSTANCE_SIGNATURE DISPLAY
    # luneo-wm's X display (W6, xwayland-satellite on demand), when it has one.
    if [ -s "$G/xdisplay" ]; then export DISPLAY="$(cat "$G/xdisplay")"; fi
}

start_wm() {
    stop_wm
    # A copy outside the repo, run from the guest folder: the user's luneod sends a window whose
    # program or working folder lies in a project to that project's island.
    cp "$(cat "$G/wm-bin")" "$G/luneo-wm"
    rm -f "$G/wm.log" "$G/xdisplay"
    if [ "$HOST_KIND" = wm ]; then
        start_wm_on_wm
        return
    fi
    ws=$(cat "$G/ws")
    # Placed by its app_id (a window rule), not by the exec rule: Hyprland's exec rule missed
    # the winit window and put it on the user's active workspace.
    r=$(host eval "hl.window_rule({ match = { class = \"^$APP_ID\$\" }, name = \"$APP_ID\", workspace = \"$ws silent\", float = true, size = { $(cat "$G/size" | tr x ,) }, move = { 0, 0 } })")
    [ "$r" = ok ] || { echo "window rule refused: $r" >&2; exit 1; }
    host dispatch "hl.dsp.exec_cmd(\"$G/run.sh\", { workspace = \"$ws silent\" })" >/dev/null
    # Its X display too (none without xwayland-satellite).
    wait_wm_up
    # Its window must sit on the invisible monitor, never on the user's: end it at once if not.
    i=0
    while ! host clients -j | jq -e '.[] | select(.class == "'$APP_ID'")' >/dev/null && [ $i -lt 30 ]; do
        sleep 0.05; i=$((i + 1))
    done
    if host clients -j | jq -e '.[] | select(.class == "'$APP_ID'") | select(.monitor != '"$(out_id)"')' >/dev/null; then
        stop_wm
        echo "the luneo-wm window landed on the user's screen: stopped" >&2
        exit 1
    fi
}

# On a luneo-wm host: one unit (a process started here would die with the caller) holds the
# virtual output and runs luneo-wm as its child; the output takes windows of that child only
# (claim_process) and ends with it.
start_wm_on_wm() {
    . "$G/host_env"
    w=$(cut -dx -f1 "$G/size"); h=$(cut -dx -f2 "$G/size")
    systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
    systemctl --user reset-failed "$OUT_UNIT" 2>/dev/null || true
    rm -f "$G/out-ready"
    # luneo-wm gives virtual outputs to luneod only (B-11): through the host's luneod when it
    # runs, else straight (a debug host with LUNEO_WM_VOUT_ANY=1).
    if host_luneod; then
        holder="$BIN/luneo test-output create"
    else
        holder="$BIN/luneo-wm msg virtual-output"
    fi
    systemd-run --user --quiet --unit="$OUT_UNIT" --collect -p Restart=no -E WAYLAND_DISPLAY="$H_WD" \
        $holder "$OUT" "${w}x${h}" --app-id "$APP_ID" --ready "$G/out-ready" --exec "$G/run.sh"
    i=0
    while [ ! -s "$G/out-ready" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
    if [ ! -s "$G/out-ready" ]; then
        journalctl --user -u "$OUT_UNIT" --no-pager -n 5 -o cat >&2 || true
        echo "the host luneo-wm made no virtual output $OUT (luneod's only; a debug host guest needs LUNEO_WM_VOUT_ANY=1)" >&2
        systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
        exit 1
    fi
    wait_wm_up
    # Its window must be on the virtual output, never in the host's world (the user's screens).
    sleep 0.3
    if [ -n "$(host_wm_windows)" ]; then
        stop_wm
        echo "the luneo-wm window landed in the host's world (not on $OUT): stopped" >&2
        exit 1
    fi
}

# Whether the host's luneod answers (its IPC socket on the host's display).
host_luneod() {
    . "$G/host_env"
    WAYLAND_DISPLAY="$H_WD" "$BIN/luneo" ping >/dev/null 2>&1
}

# The guest's socket, then its X display (printed once the backend is up).
wait_wm_up() {
    i=0
    while [ ! -S "$XDG_RUNTIME_DIR/$SOCK" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
    [ -S "$XDG_RUNTIME_DIR/$SOCK" ] || { echo "luneo-wm did not start (see $G/wm.log)" >&2; exit 1; }
    i=0
    while ! grep -q '^WAYLAND_DISPLAY=' "$G/wm.log" 2>/dev/null && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
    sed -n 's/^DISPLAY=//p' "$G/wm.log" | head -1 > "$G/xdisplay"
}

# Every luneo-wm of this guest: the pid file's, and any other copy run from the guest folder (a
# luneo-wm whose pid file is gone, e.g. a hung one an earlier stop gave up on).
wm_pids() {
    { [ -f "$G/pid" ] && cat "$G/pid"; pgrep -f "^$G/luneo-wm( |\$)" || true; } | sort -u | while read -r p; do
        if kill -0 "$p" 2>/dev/null; then echo "$p"; fi
    done
}

# Ends luneo-wm before its output goes: a hung luneo-wm ignores SIGTERM (its signal handler runs in
# the stuck event loop), so after 3 s it gets SIGKILL. A window left when the output is removed
# lands on the user's screen (a-06, 2026-12-14).
stop_wm() {
    pids=$(wm_pids)
    if [ -n "$pids" ]; then
        kill $pids 2>/dev/null || true
        i=0
        while [ -n "$(wm_pids)" ] && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
        pids=$(wm_pids)
        if [ -n "$pids" ]; then
            echo "luneo-wm ($pids) did not end on SIGTERM: SIGKILL" >&2
            kill -9 $pids 2>/dev/null || true
            i=0
            while [ -n "$(wm_pids)" ] && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
        fi
    fi
    rm -f "$G/pid"
    if [ "$HOST_KIND" = wm ]; then
        # The holder ends with luneo-wm, its child (the virtual output goes with it).
        systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
    fi
}

# The guest's host windows (app_id $APP_ID) as "pid address" lines.
guest_windows() {
    if [ "$HOST_KIND" = wm ]; then
        host_wm_windows
    else
        host clients -j | jq -r '.[] | select(.class == "'$APP_ID'") | "\(.pid) \(.address)"'
    fi
}

out_id() { host monitors all -j | jq '[.[] | select(.name == "'$OUT'") | .id][0] // -1'; }

start_luneod() {
    # luneod's test switches (LUNEO_TEST_*) exist only in a debug luneod (`cargo build -p luneod`).
    case "${GUEST_ENV:-}" in
    *LUNEO_TEST_*) luneod_bin=${LUNEOD_BIN:-$REPO/target/debug/luneod} ;;
    *) luneod_bin=${LUNEOD_BIN:-$BIN/luneod} ;;
    esac
    systemctl --user stop "$UNIT" 2>/dev/null || true
    systemctl --user reset-failed "$UNIT" 2>/dev/null || true
    systemd-run --user --quiet --unit="$UNIT" --collect -p Restart=no \
        -E LUNEO_GUEST=1 -E LUNEO_WM=1 -E WAYLAND_DISPLAY=$SOCK -E HYPRLAND_INSTANCE_SIGNATURE= \
        -E LUNEO_CONFIG="$G/cfg/luneo.toml" -E XDG_STATE_HOME="$G/state" \
        -E CLAUDE_CONFIG_DIR="$G/claude" -E DBUS_SESSION_BUS_ADDRESS="unix:path=$G/bus" \
        -E XDG_DATA_HOME="$G/share" -E DISPLAY="$(cat "$G/xdisplay" 2>/dev/null)" \
        $(for kv in ${GUEST_ENV:-}; do printf -- '-E %s ' "$kv"; done) \
        "$luneod_bin"
    i=0
    while [ ! -S "$XDG_RUNTIME_DIR/luneo-$SOCK.sock" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
    # For luneo mcp --guest (it reads the display name from here).
    echo "$SOCK" > "$G/wd"
}

stop_all() {
    # One by one: a unit that is gone already (luneod ended with luneo-wm) fails the whole call.
    systemctl --user stop "$UNIT" 2>/dev/null || true
    systemctl --user stop "$BUS_UNIT" 2>/dev/null || true
    rm -f "$G/wd"
    stop_wm
    # Never remove the output while a guest window is still on it: it would move to the user's
    # screen. Its process must go first; if it doesn't, the output stays and stop fails.
    if [ -n "$(guest_windows)" ]; then
        guest_windows | while read -r p _; do
            [ "$(readlink "/proc/$p/exe" 2>/dev/null)" = "$G/luneo-wm" ] && kill -9 "$p" 2>/dev/null || true
        done
        i=0
        while [ -n "$(guest_windows)" ] && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    fi
    if [ -n "$(guest_windows)" ]; then
        echo "a $APP_ID window is still open ($(guest_windows | tr '\n' ' ')): output $OUT kept, stop failed" >&2
        exit 1
    fi
    if [ "$HOST_KIND" = wm ]; then
        # The virtual output ends with its holder (luneo-wm asks any window left on it to close
        # and never shows it elsewhere).
        systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
    elif host monitors all -j | grep -q "\"$OUT\""; then
        host output remove "$OUT" >/dev/null
        if host monitors all -j | grep -q "\"$OUT\""; then
            echo "output $OUT is still there after removing it" >&2
            exit 1
        fi
    fi
    # The user's session environment must still point at the user's compositor.
    if [ -f "$G/host_env" ]; then
        . "$G/host_env"
        H_SYS_WD=${H_SYS_WD-$H_WD}
        if [ -n "$H_SYS_WD" ] && [ "$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')" != "$H_SYS_WD" ]; then
            echo "restoring the user's session environment" >&2
            systemctl --user set-environment WAYLAND_DISPLAY="$H_SYS_WD"
            [ -z "$H_SIG" ] || systemctl --user set-environment HYPRLAND_INSTANCE_SIGNATURE="$H_SIG"
        fi
    fi
}

case "${1:-}" in
start)
    [ "$HOST_KIND" = wm ] || [ -n "$HOST_SIG" ] || { echo "no HYPRLAND_INSTANCE_SIGNATURE (and no LUNEO_WM)" >&2; exit 1; }
    [ -x "$BIN/luneo-wm" ] && [ -x "$BIN/luneod" ] || { echo "build first: cargo build --release --workspace" >&2; exit 1; }
    # One start at a time across all guests: each places its test output right of all others.
    exec 9>"$XDG_RUNTIME_DIR/luneo-guest-start.lock"
    flock 9
    # A guest still running is stopped the way its host needs.
    kind=$HOST_KIND
    [ ! -f "$G/host_kind" ] || HOST_KIND=$(cat "$G/host_kind")
    stop_all
    HOST_KIND=$kind
    size=${2:-1600x900}
    # sessions/ exists before luneod starts: it watches it only when it is there.
    mkdir -p "$G/state" "$G/claude/sessions" "$G/cfg" "$G/share/luneo"
    # H_WD: the host's display (luneo-wm starts there); H_SYS_WD: what the user's systemd
    # environment says now, restored by stop if something in the guest changed it. On a Hyprland
    # host both are the caller's display (as before); on a luneo-wm host the caller may be a guest
    # itself (a luneo-wm guest hosting another), whose display the user's session must never get.
    if [ "$HOST_KIND" = wm ]; then
        sys_wd=$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')
    else
        sys_wd=${WAYLAND_DISPLAY:?}
    fi
    printf 'H_WD=%s\nH_SIG=%s\nH_SYS_WD=%s\n' "${WAYLAND_DISPLAY:?}" "$HOST_SIG" "$sys_wd" > "$G/host_env"
    for d in sounds emoji templates themes; do ln -sfn "$REPO/assets/$d" "$G/share/luneo/$d"; done
    home_share=${XDG_DATA_HOME:-$HOME/.local/share}
    for d in applications icons; do [ -d "$home_share/$d" ] && ln -sfn "$home_share/$d" "$G/share/$d"; done
    if [ ! -f "$G/cfg/luneo.toml" ] || grep -q '^# wm-guest.sh default' "$G/cfg/luneo.toml"; then
        printf '# wm-guest.sh default\n[theme]\napps = false\n\n[idle]\nenabled = false\n' > "$G/cfg/luneo.toml"
    fi
    echo "$HOST_KIND" > "$G/host_kind"
    w=${size%x*}; h=${size#*x}
    echo "$size" > "$G/size"
    if [ "$HOST_KIND" = wm ]; then
        # luneo-wm has no keyboard list to ask: the caller's XKB_DEFAULT_LAYOUT, else us. The
        # virtual output comes with luneo-wm (start_wm_on_wm).
        layout=${XKB_DEFAULT_LAYOUT:-us}
    else
        layout=$(host devices -j | jq -r '[.keyboards[] | select(.main)][0].layout // "us"')
        # The invisible monitor, right of everything with a gap the pointer never crosses.
        right=$(host monitors all -j | jq '[.[] | select(.name != "'$OUT'") | .x + (.width / .scale)] | max | floor')
        host output create headless "$OUT" >/dev/null
        host eval "hl.monitor({ output = \"$OUT\", mode = \"${w}x${h}@60\", position = \"$((right + 2000))x0\", scale = 1 })" >/dev/null
        i=0
        while ! host monitors -j | jq -e '.[] | select(.name == "'$OUT'")' >/dev/null && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
        host monitors -j | jq -r '.[] | select(.name == "'$OUT'") | .activeWorkspace.id' > "$G/ws"
    fi

    # Test switches are compiled into debug builds only (crates/wm/src/privileged.rs).
    wm_bin=${WM_BIN:-$BIN/luneo-wm}
    case "${WM_ENV:-}" in
    *_ANY=1* | *TEST_*=1*) wm_bin=${WM_BIN:-$REPO/target/debug/luneo-wm} ;;
    esac
    [ -x "$wm_bin" ] || { echo "missing $wm_bin (cargo build -p luneo-wm)" >&2; exit 1; }
    echo "$wm_bin" > "$G/wm-bin"

    cat > "$G/run.sh" <<EOF
#!/bin/sh
unset HYPRLAND_INSTANCE_SIGNATURE DISPLAY
echo \$\$ > "$G/pid"
export XKB_DEFAULT_LAYOUT="$layout" LUNEO_WM_APP_ID=$APP_ID XDG_STATE_HOME="$G/state" LUNEO_CONFIG="$G/cfg/luneo.toml" LUNEO_GUEST=1 ${WM_ENV:-}
cd "$G"
exec "$G/luneo-wm" --socket $SOCK > "$G/wm.log" 2>&1
EOF
    chmod +x "$G/run.sh"
    start_wm

    systemctl --user stop "$BUS_UNIT" 2>/dev/null || true
    rm -f "$G/bus"
    systemd-run --user --quiet --unit="$BUS_UNIT" --collect dbus-daemon --session --nofork --address="unix:path=$G/bus"
    i=0
    while [ ! -S "$G/bus" ] && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    start_luneod
    echo "luneo-wm guest: WAYLAND_DISPLAY=$SOCK on $OUT; files in $G"
    ;;
run)
    shift
    guest_env
    exec "$@"
    ;;
shot)
    [ -f "$G/pid" ] || { echo "not running" >&2; exit 1; }
    if [ "$HOST_KIND" = wm ] && host_luneod; then
        # grim can't capture on a release luneo-wm: the host's luneod does (B-11).
        WAYLAND_DISPLAY="$H_WD" "$BIN/luneo" test-output shot "$OUT" "${2:?file}" >/dev/null
    else
        grim -o "$OUT" "${2:?file}"
    fi
    ;;
restart)
    [ -f "$G/run.sh" ] || { echo "start first" >&2; exit 1; }
    start_wm
    start_luneod
    ;;
luneod)
    # Only the guest luneod again (luneo-wm and its windows stay).
    [ -f "$G/run.sh" ] || { echo "start first" >&2; exit 1; }
    start_luneod
    ;;
log)
    tail -n "${2:-40}" "$G/wm.log" 2>/dev/null || true
    journalctl --user -u "$UNIT" --no-pager -n "${2:-40}"
    ;;
stop)
    stop_all
    ;;
*)
    sed -n '2,36p' "$0"
    exit 2
    ;;
esac
