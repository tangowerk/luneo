#!/bin/sh
# luneo-wm as a guest for tests: luneo's own compositor nested in a window on an invisible
# virtual output of the user's luneo-wm, with a guest luneod inside (LUNEO_GUEST=1, own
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
# passes extra variables to the guest luneod (kept over `restart` and `luneod`), WM_ENV="A=1" to luneo-wm (at `start`), e.g.
# WM_ENV="LUNEO_WM_SPLIT=2" for two outputs side by side in the window (W5 test bed) or
# LUNEO_WM_VKBD_ANY=1 to let wtype type and `luneo-wm msg pointer|click|drag|scroll` move
# (virtual keyboard and pointer are luneod's only), LUNEO_WM_TEST_LOCK_INPUT=1 to let them reach
# the lock screen (luneo-wm drops virtual input while locked), LUNEO_WM_CAPTURE_ANY=1 (grim),
# LUNEO_WM_DATA_CONTROL_ANY=1 (wl-paste), LUNEO_WM_LOCK_ANY=1 (other lockers),
# LUNEO_WM_OUTPUTS_ANY=1 (`luneo-wm msg disable-output`), LUNEO_WM_WINDOWS_ANY=1 (`luneo-wm msg
# minimize|geometry|focus-quiet|where`), LUNEO_WM_KEYS_ANY=1 (`luneo-wm msg capture`),
# LUNEO_WM_TEST_KEY_HELD=MS (`luneo-wm msg key` holds a hold-to-talk binding that long),
# LUNEO_WM_ZOOM_ANY=1 (`luneo-wm msg zoom`), LUNEO_WM_VOUT_ANY=1 (`luneo-wm msg virtual-output`:
# this guest can host another one, see below). These test switches exist only in a
# debug luneo-wm: with one in WM_ENV the guest runs target/debug/luneo-wm (`cargo build -p
# luneo-wm` first; WM_BIN=… picks another binary). luneo-wm always gets LUNEO_GUEST=1. The binary chosen at `start` is kept for `restart`.
# GUEST_ENV="LUNEO_GUEST_ASK=<agent name>": the guest asks that MCP client for its grant like a
# real desktop (B-187 dialog tests; others stay auto-granted).
# Likewise a LUNEO_TEST_* switch in GUEST_ENV (LUNEO_TEST_LID_FILE: the lid from a file,
# crates/luneod/src/lid.rs) runs target/debug/luneod (LUNEOD_BIN=… picks another).
# Named instances run side by side (LUNEO_GUEST_NAME=a or .luneo-guest-name, see
# scripts/guest-name.sh): files in luneo-wm-guest-a, socket wayland-luneo-wm-a, output
# LUNEO-TEST-wm-a. `luneo mcp --guest` reaches this guest.
#
# Host: luneo-wm (LUNEO_WM set, A-13). The output is a virtual output of luneo_wm_v1 v10: the
# unit luneo-wm-guest[-NAME]-out runs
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
OUT_UNIT=$UNIT-out
# On a luneo-wm host: its windows by app_id (luneo-wm msg state).
host_wm_windows() {
    "$BIN/luneo-wm" msg state 2>/dev/null | jq -r '.windows[]? | select(.app_id == "'$APP_ID'") | "\(.pid) \(.id)"'
}

guest_env() {
    [ -f "$G/pid" ] || { echo "luneo-wm guest is not running (scripts/wm-guest.sh start)" >&2; exit 1; }
    # LUNEO_GUEST: programs started here talk to the guest's services, never to the user's.
    export WAYLAND_DISPLAY=$SOCK LUNEO_WM=1 LUNEO_GUEST=1 PATH="$BIN:$PATH"
    export DBUS_SESSION_BUS_ADDRESS="unix:path=$G/bus" XDG_STATE_HOME="$G/state" LUNEO_CONFIG="$G/cfg/luneo.toml"
    unset DISPLAY
    # luneo-wm's X display (W6/W10a, its own Xwayland on demand), when it has one.
    if [ -s "$G/xdisplay" ]; then export DISPLAY="$(cat "$G/xdisplay")"; fi
}

start_wm() {
    stop_wm
    # A copy outside the repo, run from the guest folder: the user's luneod sends a window whose
    # program or working folder lies in a project to that project's workspace.
    cp "$(cat "$G/wm-bin")" "$G/luneo-wm"
    rm -f "$G/wm.log" "$G/xdisplay"
    start_wm_on_wm
}

# One unit (a process started here would die with the caller) holds the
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
        # The guest is for luneo's development only (B-211): the host's luneod refuses it to a
        # coding agent of another project (asked here: below systemd-run the agent isn't visible).
        # An older luneod without the check answers otherwise: go on.
        why=$(WAYLAND_DISPLAY="$H_WD" "$BIN/luneo" test-output check 2>&1) || case $why in
            *"development only"*) echo "$why" >&2; exit 1 ;;
        esac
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
    # Its copy goes too (start_wm makes it again): a debug one is 260 MB, and the runtime folder is the user's as well.
    rm -f "$G/pid" "$G/luneo-wm"
    # The holder ends with luneo-wm, its child (the virtual output goes with it).
    systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
}

# The guest's host windows (app_id $APP_ID) as "pid id" lines.
guest_windows() { host_wm_windows; }

start_luneod() {
    # `restart` and `luneod` keep the variables of `start` (a lost PULSE_SINK played a test on the real speakers).
    if [ -n "${GUEST_ENV:-}" ]; then echo "$GUEST_ENV" > "$G/guest-env"; else GUEST_ENV=$(cat "$G/guest-env" 2>/dev/null || true); fi
    # luneod's test switches (LUNEO_TEST_*) exist only in a debug luneod (`cargo build -p luneod`).
    case "${GUEST_ENV:-}" in
    *LUNEO_TEST_*) luneod_bin=${LUNEOD_BIN:-$REPO/target/debug/luneod} ;;
    *) luneod_bin=${LUNEOD_BIN:-$BIN/luneod} ;;
    esac
    systemctl --user stop "$UNIT" 2>/dev/null || true
    systemctl --user reset-failed "$UNIT" 2>/dev/null || true
    systemd-run --user --quiet --unit="$UNIT" --collect -p Restart=no \
        -E LUNEO_GUEST=1 -E LUNEO_WM=1 -E WAYLAND_DISPLAY=$SOCK \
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
    # The apps' services outlive luneod: this guest's own ones (named after its display).
    systemctl --user stop "luneo-*-$SOCK.service" 2>/dev/null || true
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
    # The virtual output ends with its holder (luneo-wm asks any window left on it to close and
    # never shows it elsewhere).
    systemctl --user stop "$OUT_UNIT" 2>/dev/null || true
    # The user's session environment must still point at the user's compositor.
    if [ -f "$G/host_env" ]; then
        . "$G/host_env"
        H_SYS_WD=${H_SYS_WD-$H_WD}
        if [ -n "$H_SYS_WD" ] && [ "$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')" != "$H_SYS_WD" ]; then
            echo "restoring the user's session environment" >&2
            systemctl --user set-environment WAYLAND_DISPLAY="$H_SYS_WD"
        fi
    fi
}

case "${1:-}" in
start)
    [ -n "${LUNEO_WM:-}" ] || { echo "needs a luneo-wm host (LUNEO_WM is not set)" >&2; exit 1; }
    [ -x "$BIN/luneo-wm" ] && [ -x "$BIN/luneod" ] || { echo "build first: cargo build --release --workspace" >&2; exit 1; }
    # One start at a time across all guests: each places its test output right of all others.
    exec 9>"$XDG_RUNTIME_DIR/luneo-guest-start.lock"
    flock 9
    stop_all
    size=${2:-1600x900}
    # sessions/ exists before luneod starts: it watches it only when it is there.
    mkdir -p "$G/state" "$G/claude/sessions" "$G/cfg" "$G/share/luneo"
    # H_WD: the host's display (luneo-wm starts there); H_SYS_WD: what the user's systemd
    # environment says now, restored by stop if something in the guest changed it. The caller may be
    # a guest itself (a luneo-wm guest hosting another), whose display the user's session must never get.
    sys_wd=$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')
    printf 'H_WD=%s\nH_SYS_WD=%s\n' "${WAYLAND_DISPLAY:?}" "$sys_wd" > "$G/host_env"
    for d in sounds emoji templates themes; do ln -sfn "$REPO/assets/$d" "$G/share/luneo/$d"; done
    home_share=${XDG_DATA_HOME:-$HOME/.local/share}
    for d in applications icons; do [ -d "$home_share/$d" ] && ln -sfn "$home_share/$d" "$G/share/$d"; done
    rm -f "$G/guest-env"
    if [ ! -f "$G/cfg/luneo.toml" ] || grep -q '^# wm-guest.sh default' "$G/cfg/luneo.toml"; then
        # A fresh default: luneod turns the features on once per state (optional/migrate.rs), so that starts over too.
        rm -f "$G/state/luneo/apps.json"
        printf '# wm-guest.sh default\n[theme]\napps = false\n\n[idle]\nenabled = false\n' > "$G/cfg/luneo.toml"
    fi
    rm -f "$G/host_kind" "$G/ws"
    echo "$size" > "$G/size"
    # luneo-wm has no keyboard list to ask: the caller's XKB_DEFAULT_LAYOUT, else us. The virtual
    # output comes with luneo-wm (start_wm_on_wm).
    layout=${XKB_DEFAULT_LAYOUT:-us}

    # Test switches are compiled into debug builds only (crates/wm/src/privileged.rs).
    wm_bin=${WM_BIN:-$BIN/luneo-wm}
    case "${WM_ENV:-}" in
    *_ANY=1* | *TEST_*=[1-9]*) wm_bin=${WM_BIN:-$REPO/target/debug/luneo-wm} ;;
    esac
    [ -x "$wm_bin" ] || { echo "missing $wm_bin (cargo build -p luneo-wm)" >&2; exit 1; }
    echo "$wm_bin" > "$G/wm-bin"

    cat > "$G/run.sh" <<EOF
#!/bin/sh
unset DISPLAY
echo \$\$ > "$G/pid"
export XKB_DEFAULT_LAYOUT="$layout" LUNEO_WM_APP_ID=$APP_ID XDG_STATE_HOME="$G/state" LUNEO_CONFIG="$G/cfg/luneo.toml" LUNEO_GUEST=1 ${WM_ENV:-}
cd "$G"
exec "$G/luneo-wm" --socket $SOCK > "$G/wm.log" 2>&1
EOF
    chmod +x "$G/run.sh"
    start_wm

    systemctl --user stop "$BUS_UNIT" 2>/dev/null || true
    rm -f "$G/bus"
    # The guest's xdg-document-portal (xdg-desktop-portal needs one) gets a runtime dir of its own:
    # in the user's it takes the FUSE mount $XDG_RUNTIME_DIR/doc and the user's document portal
    # dies (exit 21). A service file of the same name in a directory listed before the standard
    # ones shadows the system's.
    mkdir -p "$G/dbus-services" "$G/xdg-run"
    chmod 700 "$G/xdg-run"
    printf '[D-BUS Service]\nName=org.freedesktop.portal.Documents\nExec=/usr/bin/env XDG_RUNTIME_DIR=%s /usr/lib/xdg-document-portal\n' "$G/xdg-run" > "$G/dbus-services/org.freedesktop.portal.Documents.service"
    cat > "$G/bus.conf" <<EOF2
<!DOCTYPE busconfig PUBLIC "-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN"
 "http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd">
<busconfig>
  <servicedir>$G/dbus-services</servicedir>
  <include>/usr/share/dbus-1/session.conf</include>
</busconfig>
EOF2
    systemd-run --user --quiet --unit="$BUS_UNIT" --collect dbus-daemon --config-file="$G/bus.conf" --nofork --address="unix:path=$G/bus"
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
    if host_luneod; then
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
    sed -n '2,43p' "$0"
    exit 2
    ;;
esac
