#!/usr/bin/env bash
# Builds luneo and installs it for the current user (no root):
#   ~/.local/bin/{luneod,luneo,luneo-lock,luneo-rec,luneo-cast,luneo-edit,luneo-wa}, ~/.local/share/luneo/{sounds/,emoji/,themes/,templates/},
#   ~/.config/systemd/user/luneod.service (enabled). luneod generates the Hyprland config, binds included
#   (~/.config/hypr/luneo.lua from luneo.toml, M12a; the first start backs up hyprland.lua).
# Usage: scripts/install-user.sh [--no-build]
set -euo pipefail
repo=$(realpath "$(dirname "$0")/..")
bin=$HOME/.local/bin
share=$HOME/.local/share/luneo
unitdir=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user

[[ ${1:-} == --no-build ]] || cargo build --release --workspace --manifest-path "$repo/Cargo.toml"

install -Dm755 "$repo/target/release/luneod" "$bin/luneod"
install -Dm755 "$repo/target/release/luneo" "$bin/luneo"
install -Dm755 "$repo/target/release/luneo-lock" "$bin/luneo-lock"
install -Dm755 "$repo/target/release/luneo-rec" "$bin/luneo-rec"
install -Dm755 "$repo/target/release/luneo-cast" "$bin/luneo-cast"
install -Dm755 "$repo/target/release/luneo-edit" "$bin/luneo-edit"
install -Dm755 "$repo/target/release/luneo-wa" "$bin/luneo-wa"
rm -f "$share/binds.sh"
install -Dm644 -t "$share/sounds" "$repo"/assets/sounds/*.oga
install -Dm644 -t "$share/emoji" "$repo"/assets/emoji/*
# App theme templates (rendered by luneod into ~/.local/state/luneo/theme).
rm -rf "$share/templates"
(cd "$repo/assets/templates" && find . -type f -exec install -Dm644 {} "$share/templates/{}" \;)
rm -rf "$share/backgrounds"
for d in "$repo"/assets/themes/*/backgrounds; do
  install -Dm644 -t "$share/themes/$(basename "$(dirname "$d")")/backgrounds" "$d"/*
done
for f in "$repo"/assets/themes/*/theme.toml; do
  install -Dm644 "$f" "$share/themes/$(basename "$(dirname "$f")")/theme.toml"
done
rm -rf "$share/omarchy"

mkdir -p "$unitdir"
sed -e "s|^ExecStart=.*|ExecStart=$bin/luneod|" \
    -e "/^ExecStart=/a Environment=LUNEO=$bin/luneo" \
    "$repo/contrib/systemd/luneod.service" > "$unitdir/luneod.service"

# Speech to text for dictation (B-061): only where FastFlowLM is installed; enabled once the NPU
# can lock memory (luneo doctor says what is missing).
if command -v flm >/dev/null; then
  sed -e "s|^ExecStart=/usr/bin/flm|ExecStart=$(command -v flm)|" \
      "$repo/contrib/systemd/luneo-stt.service" > "$unitdir/luneo-stt.service"
fi

systemctl --user daemon-reload
if [ -f "$unitdir/luneo-stt.service" ] && [ "$(ulimit -l)" = unlimited ]; then
  systemctl --user enable --now luneo-stt.service
fi
systemctl --user stop luneod-dev.service 2>/dev/null || true
systemctl --user enable luneod.service
systemctl --user restart luneod.service

if command -v claude >/dev/null && claude mcp get luneo >/dev/null 2>&1; then
  claude mcp remove -s user luneo >/dev/null
  claude mcp add -s user luneo -- "$bin/luneo" mcp >/dev/null
fi
systemctl --user --no-pager status luneod.service | head -5

# luneo-lock refuses to lock without its PAM service (system file, needs root).
if ! cmp -s "$repo/pam/luneo" /etc/pam.d/luneo; then
  echo "warning: /etc/pam.d/luneo is missing or differs; the lock screen won't lock. Install it with:" >&2
  echo "  sudo install -m644 $repo/pam/luneo /etc/pam.d/luneo" >&2
fi
