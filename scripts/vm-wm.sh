#!/bin/sh
# luneo-wm in a throwaway test VM (os-tester, W5). Two halves:
#
#   scripts/vm-wm.sh bundle          (host) pack target/release binaries + session files into
#                                    target/vm-wm-bundle.tar.gz for `os-tester exec copy_in`
#   sh vm-wm.sh install BUNDLE       (in the VM, as the test user) unpack: binaries and session
#                                    files to /usr, kitty, autologin on tty3
#   sh vm-wm.sh tty direct|session|off  (in the VM) what the tty3 login runs: luneo-wm with
#                                    luneod (--exec), luneo-session, or a plain shell
#   sh vm-wm.sh go                   (in the VM) switch to tty3 (restarts its getty)
#   sh vm-wm.sh unplug|replug [CONN] (in the VM) force a connector off / let the driver detect it
#                                    again (hotplug test; sysfs status)
#
# Never on the host: tty, go and unplug act on the machine they run on.
set -eu

cmd=${1:-}
case "$cmd" in
install | tty | go | unplug | replug)
    # These change the machine they run on: only inside a VM.
    systemd-detect-virt --vm -q || { echo "refusing: not a VM" >&2; exit 1; }
    ;;
esac
case "$cmd" in
bundle)
    REPO=$(cd "$(dirname "$0")/.." && pwd)
    d=$(mktemp -d)
    mkdir -p "$d/b/bin" "$d/b/session"
    for b in luneo-wm luneod luneo luneo-lock; do cp "$REPO/target/release/$b" "$d/b/bin/"; done
    cp "$REPO/pam/luneo" "$d/b/session/pam-luneo"
    cp "$REPO"/contrib/session/* "$d/b/session/"
    cp "$REPO/contrib/systemd/luneod.service" "$d/b/session/"
    cp "$0" "$d/b/vm-wm.sh"
    tar -C "$d" -czf "$REPO/target/vm-wm-bundle.tar.gz" b
    rm -rf "$d"
    echo "$REPO/target/vm-wm-bundle.tar.gz"
    ;;
install)
    bundle=${2:?bundle}
    t=$(mktemp -d)
    tar -C "$t" -xzf "$bundle"
    sudo install -m755 "$t"/b/bin/* /usr/bin/
    sudo install -m755 "$t/b/session/luneo-session" /usr/bin/luneo-session
    sudo install -Dm644 "$t/b/session/luneo.desktop" /usr/share/wayland-sessions/luneo.desktop
    for u in luneo-wm.service luneo-wm-shutdown.target luneod.service; do
        sudo install -Dm644 "$t/b/session/$u" "/usr/lib/systemd/user/$u"
    done
    # luneo-lock's PAM service (W6: lock tests with the VM's test user).
    sudo install -Dm644 "$t/b/session/pam-luneo" /etc/pam.d/luneo
    install -m755 "$t/b/vm-wm.sh" "$HOME/vm-wm.sh"
    command -v xwayland-satellite >/dev/null || sudo pacman -S --noconfirm --needed xwayland-satellite xorg-xwayland >/dev/null
    command -v kitty >/dev/null || sudo pacman -S --noconfirm --needed kitty >/dev/null
    sudo mkdir -p /etc/systemd/system/getty@tty3.service.d
    printf '[Service]\nExecStart=\nExecStart=-/sbin/agetty -o "-p -f -- \\\\u" --noclear --autologin %s %%I $TERM\n' "$USER" |
        sudo tee /etc/systemd/system/getty@tty3.service.d/autologin.conf >/dev/null
    sudo systemctl daemon-reload
    grep -q luneo-tty "$HOME/.bash_profile" 2>/dev/null || cat >> "$HOME/.bash_profile" <<'EOF'
# luneo-tty: what tty3 runs (scripts/vm-wm.sh tty)
if [ "$(tty)" = /dev/tty3 ] && [ -f "$HOME/.luneo-tty" ]; then
    case "$(cat "$HOME/.luneo-tty")" in
    direct) LUNEO_WM_STATS=1 luneo-wm --backend drm --exec luneod 2> "$HOME/wm.log"; echo "luneo-wm ended: $?" >> "$HOME/wm.log" ;;
    session) LUNEO_WM_STATS=1 luneo-session 2> "$HOME/session.log"; echo "luneo-session ended: $?" >> "$HOME/session.log" ;;
    esac
fi
EOF
    # The same for fish as login shell (CachyOS).
    mkdir -p "$HOME/.config/fish/conf.d"
    cat > "$HOME/.config/fish/conf.d/luneo-tty.fish" <<'EOF'
# luneo-tty: what tty3 runs (scripts/vm-wm.sh tty)
if status is-login; and test (tty) = /dev/tty3; and test -f $HOME/.luneo-tty
    switch (cat $HOME/.luneo-tty)
        case direct
            env LUNEO_WM_STATS=1 luneo-wm --backend drm --exec luneod 2> $HOME/wm.log
            echo "luneo-wm ended: $status" >> $HOME/wm.log
        case session
            env LUNEO_WM_STATS=1 luneo-session 2> $HOME/session.log
            echo "luneo-session ended: $status" >> $HOME/session.log
    end
end
EOF
    rm -rf "$t"
    echo installed
    ;;
tty)
    case "${2:-}" in
    direct | session) echo "$2" > "$HOME/.luneo-tty" ;;
    off) rm -f "$HOME/.luneo-tty" ;;
    *) echo "tty direct|session|off" >&2; exit 2 ;;
    esac
    ;;
go)
    sudo systemctl restart getty@tty3.service
    sudo chvt 3
    ;;
unplug | replug)
    conn=${2:-}
    if [ -z "$conn" ]; then
        conn=$(ls -d /sys/class/drm/card*-*/ | head -1 | xargs basename)
    fi
    # off forces the connector disconnected; detect gives it back to the driver.
    v=detect
    [ "$cmd" = unplug ] && v=off
    echo "$v" | sudo tee "/sys/class/drm/$conn/status" >/dev/null
    # virtio-gpu sends no hotplug uevent for a forced status: send one as the kernel would.
    sudo udevadm trigger -c change "/sys/class/drm/${conn%%-*}"
    echo "$conn: $(cat /sys/class/drm/$conn/status)"
    ;;
*)
    sed -n '2,15p' "$0" >&2
    exit 2
    ;;
esac
