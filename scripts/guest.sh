#!/bin/sh
# A guest luneo for UI tests that never touch the user's session: a nested Hyprland in a window on
# an invisible headless monitor, with its own luneod (LUNEO_GUEST=1: no polkit/bluetooth agent, no
# power profile, automount, sleep inhibitor, crash toasts or app theming), own config, state,
# Claude dir and a private session bus. Its keyboard focus is its own: panel tests don't take the
# user's keyboard.
#
#   scripts/guest.sh start [WxH]     set it up (default 1600x900)
#   scripts/guest.sh run CMD…        run CMD against the guest (luneo, wtype, grim, hyprctl …)
#   scripts/guest.sh shot FILE.png   screenshot of the guest's screen
#   scripts/guest.sh restart         restart the guest luneod (after a build)
#   scripts/guest.sh log             the guest luneod's journal
#   scripts/guest.sh check           is the user's session as it was before `start`? (also run
#                                    by `stop`; exit 1 and a list of what differs)
#   scripts/guest.sh stop            tear everything down
#
# Uses target/release and the repo's assets/ (build first). Guest files live in $XDG_RUNTIME_DIR/luneo-guest; put a test
# config into its cfg/luneo.toml before `start` to change the defaults written here.
# Several guests run side by side when named (LUNEO_GUEST_NAME=a or .luneo-guest-name in the
# checkout, see scripts/guest-name.sh): files in luneo-guest-a, units luneo-guest-a(-bus), output
# LUNEO-TEST-guest-a. `luneo mcp --guest` with the same LUNEO_GUEST_NAME talks to that guest.
# GUEST_ENV="A=1 B=2" scripts/guest.sh start|restart passes extra variables to the guest luneod
# (test hooks such as LUNEO_NET_HIDE_WIRED=1).
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
BIN=$REPO/target/release
. "$REPO/scripts/guest-name.sh"
G=${XDG_RUNTIME_DIR:?}/luneo-guest$SFX
OUT=LUNEO-TEST-guest$SFX
UNIT=luneo-guest$SFX
BUS_UNIT=luneo-guest$SFX-bus
# The user's Hyprland (the nested one gets its own signature).
HOST_SIG=${LUNEO_GUEST_HOST_SIG:-${HYPRLAND_INSTANCE_SIGNATURE:-}}

host() { HYPRLAND_INSTANCE_SIGNATURE=$HOST_SIG hyprctl "$@"; }

# The user's luneod as the session sees it: unit pid, owner of the notification name, agents.
host_state() {
    pid=$(systemctl --user show -p MainPID --value luneod 2>/dev/null || echo 0)
    notify=$(busctl --user call org.freedesktop.DBus /org/freedesktop/DBus org.freedesktop.DBus \
        GetConnectionUnixProcessID s org.freedesktop.Notifications 2>/dev/null | awk '{print $2}')
    agents=$(WAYLAND_DISPLAY="$H_WD" "$BIN/luneo" --json introspect 2>/dev/null \
        | jq -r '"bt=\(.bluetooth.agent // "-") polkit=\(.polkit.registered // "-")"' 2>/dev/null)
    printf 'S_PID=%s\nS_NOTIFY=%s\nS_AGENTS="%s"\n' "$pid" "${notify:-none}" "$agents"
}

# Compares the user's session with the snapshot taken at `start`.
check() {
    [ -f "$G/host_env" ] && [ -f "$G/host_state" ] || { echo "no snapshot (start the guest first)" >&2; return 1; }
    . "$G/host_env"
    bad=0
    say() { echo "session check: $*" >&2; bad=1; }
    for v in WAYLAND_DISPLAY HYPRLAND_INSTANCE_SIGNATURE; do
        now=$(systemctl --user show-environment | sed -n "s/^$v=//p")
        want=$H_WD; [ "$v" = HYPRLAND_INSTANCE_SIGNATURE ] && want=$H_SIG
        [ "$now" = "$want" ] || say "systemd $v is '$now', the session's is '$want'"
    done
    . "$G/host_state"
    was_pid=$S_PID was_notify=$S_NOTIFY was_agents=$S_AGENTS
    eval "$(host_state)"
    systemctl --user is-active --quiet luneod || say "the user's luneod is not running"
    [ "$S_PID" = "$was_pid" ] || say "the user's luneod restarted ($was_pid -> $S_PID)"
    [ "$S_NOTIFY" = "$S_PID" ] || say "org.freedesktop.Notifications belongs to pid $S_NOTIFY, not luneod $S_PID"
    [ "$S_AGENTS" = "$was_agents" ] || say "luneod's agents changed: $was_agents -> $S_AGENTS"
    test_ids=$(host monitors all -j | jq -c '[.[] | select(.name | startswith("LUNEO-TEST-")) | .id]')
    host clients -j | jq -e ".[] | select(.class == \"aquamarine\" and ((.monitor as \$m | $test_ids | index(\$m)) | not))" >/dev/null \
        && say "a nested compositor window is on the user's screen"
    host monitors all -j | jq -e '.[] | select(.name == "'$OUT'")' >/dev/null && [ ! -f "$G/wd" ] && say "$OUT is still there"
    [ $bad = 0 ] && echo "session check: ok"
    return $bad
}

guest_env() {
    [ -f "$G/wd" ] || { echo "guest is not running (scripts/guest.sh start)" >&2; exit 1; }
    export WAYLAND_DISPLAY="$(cat "$G/wd")" HYPRLAND_INSTANCE_SIGNATURE="$(cat "$G/sig")"
    export PATH="$BIN:$PATH" DBUS_SESSION_BUS_ADDRESS="unix:path=$G/bus" XDG_STATE_HOME="$G/state"
}

start_luneod() {
    systemctl --user stop "$UNIT" 2>/dev/null || true
    systemctl --user reset-failed "$UNIT" 2>/dev/null || true
    systemd-run --user --quiet --unit="$UNIT" --collect -p Restart=no \
        -E LUNEO_GUEST=1 -E WAYLAND_DISPLAY="$(cat "$G/wd")" -E HYPRLAND_INSTANCE_SIGNATURE="$(cat "$G/sig")" \
        -E LUNEO_CONFIG="$G/cfg/luneo.toml" -E LUNEO_HYPR_DIR="$G/hypr" -E XDG_STATE_HOME="$G/state" \
        -E CLAUDE_CONFIG_DIR="$G/claude" -E DBUS_SESSION_BUS_ADDRESS="unix:path=$G/bus" \
        -E XDG_DATA_HOME="$G/share" \
        $(for kv in ${GUEST_ENV:-}; do printf -- '-E %s ' "$kv"; done) \
        "$BIN/luneod"
    # Ready once its socket is there.
    i=0
    while [ ! -S "${XDG_RUNTIME_DIR}/luneo-$(cat "$G/wd").sock" ] && [ $i -lt 50 ]; do sleep 0.1; i=$((i + 1)); done
}

stop_all() {
    systemctl --user stop "$UNIT" "$BUS_UNIT" 2>/dev/null || true
    # The nested Hyprland first: windows on a removed monitor move to the user's screen.
    if [ -f "$G/pid" ]; then
        kill "$(cat "$G/pid")" 2>/dev/null || true
        i=0
        while kill -0 "$(cat "$G/pid")" 2>/dev/null && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    fi
    if host monitors all -j | grep -q "\"$OUT\""; then
        host output remove "$OUT" >/dev/null
    fi
    # Anything in the nested session that exported its environment (a stray autostart) would leave
    # the user's systemd/D-Bus pointing at the dead nested compositor: put the user's back.
    if [ -f "$G/host_env" ]; then
        . "$G/host_env"
        if [ "$(systemctl --user show-environment | sed -n 's/^WAYLAND_DISPLAY=//p')" != "$H_WD" ]; then
            echo "restoring the user's session environment" >&2
            systemctl --user set-environment WAYLAND_DISPLAY="$H_WD" HYPRLAND_INSTANCE_SIGNATURE="$H_SIG" DISPLAY="$H_DISPLAY"
            dbus-update-activation-environment --systemd WAYLAND_DISPLAY="$H_WD" HYPRLAND_INSTANCE_SIGNATURE="$H_SIG" DISPLAY="$H_DISPLAY"
        fi
    fi
    rm -f "$G/wd" "$G/sig" "$G/pid"
}

case "${1:-}" in
start)
    [ -n "$HOST_SIG" ] || { echo "no HYPRLAND_INSTANCE_SIGNATURE" >&2; exit 1; }
    [ -x "$BIN/luneod" ] || { echo "build first: cargo build --release --workspace" >&2; exit 1; }
    # One start at a time across all guests: each places its test output right of all others.
    exec 9>"$XDG_RUNTIME_DIR/luneo-guest-start.lock"
    flock 9
    stop_all
    size=${2:-1600x900}
    mkdir -p "$G"
    printf 'H_WD=%s\nH_SIG=%s\nH_DISPLAY=%s\n' "${WAYLAND_DISPLAY:?}" "$HOST_SIG" "${DISPLAY:-}" > "$G/host_env"
    H_WD=$WAYLAND_DISPLAY
    host_state > "$G/host_state"
    mkdir -p "$G/hypr" "$G/state" "$G/claude" "$G/cfg" "$G/nest" "$G/share/luneo"
    # luneo's data straight from the repo (not the installed copy), the user's own apps and icons.
    for d in sounds emoji templates themes; do ln -sfn "$REPO/assets/$d" "$G/share/luneo/$d"; done
    home_share=${XDG_DATA_HOME:-$HOME/.local/share}
    for d in applications icons; do [ -d "$home_share/$d" ] && ln -sfn "$home_share/$d" "$G/share/$d"; done
    # The nested Hyprland reads the loader luneod writes into $G/hypr; seed it with the output size
    # and the user's keyboard layout (Hyprland resolves binds through it).
    layout=$(host devices -j | jq -r '[.keyboards[] | select(.main)][0].layout // "us"')
    # The guest's own config (rewritten on every start unless a test put its own there): the
    # generated luneo.lua replaces the seed's monitor rule, so the size goes in here too.
    if [ ! -f "$G/cfg/luneo.toml" ] || grep -q '^# guest.sh default' "$G/cfg/luneo.toml"; then
        printf '# guest.sh default\n[theme]\napps = false\n\n[idle]\nenabled = false\n\n[hypr.input]\nkb_layout = "%s"\n\n[[hypr.monitor]]\noutput = "WAYLAND-1"\nmode = "%s"\nposition = "auto"\nscale = 1\n' "$layout" "$size" > "$G/cfg/luneo.toml"
        # The fresh default has no luneo-wm sections: the W8 migration's backup from the last
        # start would close its gate and doctor would say "luneo-wm settings missing".
        rm -f "$G/cfg/luneo.toml.pre-w8"
    fi
    if [ ! -f "$G/hypr/hyprland.lua" ]; then
        cat > "$G/hypr/hyprland.lua" <<EOF
hl.monitor({ output = "", mode = "$size", position = "auto", scale = 1 })
hl.config({ input = { kb_layout = "$layout" }, misc = { disable_hyprland_logo = true, disable_splash_rendering = true } })
EOF
    fi

    # The invisible monitor: right of everything with a gap (the user's pointer must not wander
    # onto it), sized to hold the nested window.
    right=$(host monitors all -j | jq '[.[] | select(.name != "'$OUT'") | .x + (.width / .scale)] | max | floor')
    w=${size%x*}; h=${size#*x}
    host output create headless "$OUT" >/dev/null
    host eval "hl.monitor({ output = \"$OUT\", mode = \"${w}x${h}@60\", position = \"$((right + 2000))x0\", scale = 1 })" >/dev/null
    i=0
    while ! host monitors -j | jq -e '.[] | select(.name == "'$OUT'")' >/dev/null && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    ws=$(host monitors -j | jq -r '.[] | select(.name == "'$OUT'") | .activeWorkspace.id')

    # Nested Hyprland (Wayland backend) on that workspace; it writes its pid for teardown.
    cat > "$G/nest/run.sh" <<EOF
#!/bin/sh
unset HYPRLAND_INSTANCE_SIGNATURE
echo \$\$ > "$G/pid"
exec Hyprland -c "$G/hypr/hyprland.lua" > "$G/nest/hyprland.log" 2>&1
EOF
    chmod +x "$G/nest/run.sh"
    rm -f "$G/pid"
    host dispatch "hl.dsp.exec_cmd(\"$G/nest/run.sh\", { workspace = \"$ws silent\" })" >/dev/null
    # Hyprland writes its pid and display into hypr/<signature>/hyprland.lock: find ours by pid
    # (other guests may be starting at the same time).
    i=0
    sig=
    while [ -z "$sig" ] && [ $i -lt 100 ]; do
        sleep 0.1; i=$((i + 1))
        [ -f "$G/pid" ] || continue
        pid=$(cat "$G/pid")
        for l in "$XDG_RUNTIME_DIR"/hypr/*/hyprland.lock; do
            [ -f "$l" ] && [ "$(sed -n 1p "$l")" = "$pid" ] || continue
            d=${l%/hyprland.lock}
            w=$(sed -n 2p "$l")
            [ -S "$d/.socket.sock" ] && [ -n "$w" ] && [ -S "$XDG_RUNTIME_DIR/$w" ] || continue
            sig=${d##*/}
            wd=$w
        done
    done
    [ -n "$sig" ] && [ -n "$wd" ] || { echo "nested Hyprland did not start (see $G/nest/hyprland.log)" >&2; stop_all; exit 1; }
    echo "$wd" > "$G/wd"
    echo "$sig" > "$G/sig"

    systemctl --user stop "$BUS_UNIT" 2>/dev/null || true
    rm -f "$G/bus"
    systemd-run --user --quiet --unit="$BUS_UNIT" --collect dbus-daemon --session --nofork --address="unix:path=$G/bus"
    i=0
    while [ ! -S "$G/bus" ] && [ $i -lt 30 ]; do sleep 0.1; i=$((i + 1)); done
    start_luneod
    # luneod migrated the seed into its loader + luneo.lua: load them.
    HYPRLAND_INSTANCE_SIGNATURE=$sig hyprctl reload >/dev/null
    echo "guest: $wd (Hyprland pid $pid, signature $sig) on $OUT; files in $G"
    ;;
run)
    shift
    guest_env
    exec "$@"
    ;;
shot)
    guest_env
    grim "${2:?file}"
    ;;
restart)
    guest_env
    start_luneod
    ;;
check)
    check
    ;;
log)
    journalctl --user -u "$UNIT" --no-pager -n "${2:-40}"
    ;;
stop)
    stop_all
    check
    ;;
*)
    sed -n '2,16p' "$0"
    exit 2
    ;;
esac
