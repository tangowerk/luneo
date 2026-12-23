#!/usr/bin/env bash
# Builds luneo and installs it for the current user (no root):
#   ~/.local/bin/{luneod,luneo,luneo-lock,luneo-rec,luneo-cast,luneo-stream,luneo-edit,luneo-chats,luneo-wa,luneo-games} and the programs of apps/*, ~/.local/share/luneo/{apps/,sounds/,emoji/,themes/,templates/},
#   ~/.config/systemd/user/luneod.service (enabled, restarted), luneo-wa.service (luneod starts it for WhatsApp).
# The luneo session (luneo-wm, luneo's compositor) unless --no-wm:
#   ~/.local/bin/{luneo-wm,luneo-session}, ~/.config/systemd/user/{luneo-wm.service,luneo-wm-shutdown.target}
#   (pointing at ~/.local/bin; nothing is enabled: luneo-session starts luneo-wm), and the root-owned session files
#   (wayland-sessions/luneo.desktop, the portal files) staged in ~/.local/share/luneo/system. The script never runs
#   sudo: it prints the lines that copy the staged files to /usr/share when they are missing or differ there.
#   Nothing of a running luneo session is stopped or restarted (files are replaced by rename, a running luneo-wm
#   keeps its binary; `luneo restart-wm` or the next login starts the new one). Running it twice changes nothing
#   in this part.
#
# Usage: scripts/install-user.sh [--no-build] [--no-wm | --wm-only] [--no-restart] [--wm-stats | --no-wm-stats] [--dry-run]
#        scripts/install-user.sh --uninstall-wm [--dry-run]
#   --no-build      use target/release as it is
#   --no-wm         skip the luneo session part
#   --wm-only       only the luneo session part (luneod is neither replaced nor restarted)
#   --no-restart    replace luneod's files but leave the running luneod alone: for a luneo_wm_v1 version step,
#                   where the new luneod needs the new luneo-wm (`luneo restart-wm` then starts both)
#   --wm-stats      drop-in luneo-wm.service.d/stats.conf: frame statistics in the journal;
#                   --no-wm-stats removes it (takes effect at the next luneo session)
#   --uninstall-wm  removes exactly what the luneo session part installed (before the Arch package goes in) and
#                   prints the sudo lines for the system files that no package owns
#   --dry-run       changes nothing, runs no systemctl: says what it would install, remove or run
# With HOME other than your login home (tests: HOME=/tmp/x) systemctl and claude are skipped: they would act on
# your real user manager and Claude config.
set -euo pipefail
repo=$(realpath "$(dirname "$0")/..")
bin=$HOME/.local/bin
share=$HOME/.local/share/luneo
unitdir=${XDG_CONFIG_HOME:-$HOME/.config}/systemd/user
staged=$share/system
rel=$repo/target/release

build=1 core=1 wm=1 stats= uninstall= dry= restart=1
for a in "$@"; do
  case $a in
    --no-build) build= ;;
    --no-wm) wm= ;;
    --wm-only) core= ;;
    --no-restart) restart= ;;
    --wm-stats) stats=on ;;
    --no-wm-stats) stats=off ;;
    --uninstall-wm) uninstall=1 ;;
    --dry-run) dry=1 ;;
    -h|--help) sed -n '2,/^set -e/p' "$0" | sed '$d; s/^# \{0,1\}//'; exit 0 ;;
    *) echo "install-user.sh: unknown option $a (--help)" >&2; exit 2 ;;
  esac
done
[ -n "$core$wm" ] || { echo "install-user.sh: --no-wm and --wm-only leave nothing to do" >&2; exit 2; }

# systemctl --user and claude reach the real session even with another HOME.
sys=1
login_home=$(getent passwd "$(id -u)" | cut -d: -f6)
if [ "$(realpath -m "$HOME")" != "$(realpath -m "$login_home")" ]; then
  sys=
  unitdir=$HOME/.config/systemd/user
  echo "install-user.sh: HOME=$HOME is not your login home: systemctl and claude are skipped"
fi
[ -z "$dry" ] || sys=
systemctl_user() {
  if [ -n "$sys" ]; then systemctl --user "$@"; else echo "skip: systemctl --user $*"; fi
}

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# put MODE SRC DEST: installs SRC as DEST unless DEST has that content and mode already. Written beside DEST and
# renamed over it: a running program keeps its old file.
changed=
put() {
  local mode=$1 src=$2 dst=$3
  if [ -f "$dst" ] && [ ! -L "$dst" ] && cmp -s "$src" "$dst" && [ "$(stat -c %a "$dst")" = "$mode" ]; then
    return 0
  fi
  changed=1
  if [ -n "$dry" ]; then echo "would install $dst"; return 0; fi
  mkdir -p "$(dirname "$dst")"
  local tmp
  tmp=$(mktemp "$dst.XXXXXX")
  cat "$src" > "$tmp"
  chmod "$mode" "$tmp"
  mv -f "$tmp" "$dst"
}
# gone PATH: removes a file (or an empty directory) if it is there.
gone() {
  [ -e "$1" ] || [ -L "$1" ] || return 0
  if [ -d "$1" ] && [ ! -L "$1" ]; then
    if [ -n "$dry" ]; then echo "would remove $1 (if empty)"; return 0; fi
    rmdir "$1" 2>/dev/null && changed=1
    return 0
  fi
  changed=1
  if [ -n "$dry" ]; then echo "would remove $1"; return 0; fi
  rm -f "$1"
}
# sync_tree SRC DST: DST holds exactly SRC's files (mode 644).
sync_tree() {
  local src=$1 dst=$2 f
  while IFS= read -r f; do put 644 "$src/$f" "$dst/$f"; done < <(cd "$src" && find . -type f | sed 's|^\./||')
  [ -d "$dst" ] || return 0
  while IFS= read -r f; do [ -f "$src/$f" ] || gone "$dst/$f"; done < <(cd "$dst" && find . -type f | sed 's|^\./||')
}
# owned PATH: a package owns PATH.
owned() { command -v pacman >/dev/null && pacman -Qqo "$1" >/dev/null 2>&1; }

# Root-owned files of the luneo session: staged copy (relative to $staged) → system path.
sysfiles=(
  "wayland-sessions/luneo.desktop:/usr/share/wayland-sessions/luneo.desktop"
  "xdg-desktop-portal/portals/luneo.portal:/usr/share/xdg-desktop-portal/portals/luneo.portal"
  "xdg-desktop-portal/luneo-portals.conf:/usr/share/xdg-desktop-portal/luneo-portals.conf"
)
wmfiles=("$bin/luneo-wm" "$bin/luneo-session" "$unitdir/luneo-wm.service" "$unitdir/luneo-wm-shutdown.target"
  "$unitdir/luneo-wm.service.d/stats.conf" "$unitdir/luneo-wm.service.d/probe.conf")

if [ -n "$uninstall" ]; then
  if [ -n "$sys" ] && systemctl --user -q is-active luneo-wm.service; then
    echo "install-user.sh: a luneo session runs; log out of it (to another session or a TTY) and run this again" >&2
    exit 1
  fi
  for f in "${wmfiles[@]}"; do gone "$f"; done
  gone "$unitdir/luneo-wm.service.d"
  for e in "${sysfiles[@]}"; do gone "$staged/${e%%:*}"; done
  for d in xdg-desktop-portal/portals xdg-desktop-portal wayland-sessions ""; do gone "$staged/$d"; done
  systemctl_user daemon-reload
  rm_lines=()
  for e in "${sysfiles[@]}"; do
    f=${e#*:}
    if [ -e "$f" ] && ! owned "$f"; then rm_lines+=("$(printf %q "$f")"); fi
  done
  if [ ${#rm_lines[@]} -gt 0 ]; then
    echo "The system files of the luneo session stay (no package owns them; the Arch package needs them gone):"
    echo "  sudo rm -f ${rm_lines[*]}"
  fi
  [ -n "$changed" ] || echo "install-user.sh: nothing of the luneo session part is installed"
  exit 0
fi

if [ -n "$wm" ] && owned /usr/bin/luneo-wm; then
  echo "install-user.sh: luneo-wm comes from a package: the luneo session part is skipped"
  wm=
  [ -n "$core" ] || exit 0
fi

if [ -n "$build" ]; then
  if [ -n "$dry" ]; then echo "would build: cargo build --release --workspace"; else
    cargo build --release --workspace --manifest-path "$repo/Cargo.toml"
  fi
fi

# The optional apps' programs, as their app.toml names them (docs/apps.md).
apps=$(sed -nE 's/^(window|service) = "([a-z0-9_-]+)"$/\2/p' "$repo"/apps/*/app.toml)

# Every binary before anything is installed: a missing one must not leave half an install behind.
need=()
[ -z "$core" ] || need+=(luneod luneo luneo-lock luneo-rec luneo-cast luneo-stream luneo-edit luneo-chats luneo-wa luneo-games $apps)
[ -z "$wm" ] || need+=(luneo-wm)
for b in "${need[@]}"; do
  [ -x "$rel/$b" ] || { echo "install-user.sh: $rel/$b is missing: build it first${wm:+ (or pass --no-wm for luneo-wm)}" >&2; exit 1; }
done

if [ -n "$core" ]; then
  for b in luneod luneo luneo-lock luneo-rec luneo-cast luneo-stream luneo-edit luneo-chats luneo-wa luneo-games $apps; do put 755 "$rel/$b" "$bin/$b"; done
  # The start menu's PATH lacks ~/.local/bin.
  sed "s|^Exec=|Exec=$bin/|" "$repo/contrib/games/luneo-games.desktop" > "$work/luneo-games.desktop"
  put 644 "$work/luneo-games.desktop" "${XDG_DATA_HOME:-$HOME/.local/share}/applications/luneo-games.desktop"
  gone "$share/binds.sh"
  for f in "$repo"/apps/*/app.toml; do put 644 "$f" "$share/apps/$(basename "$(dirname "$f")").toml"; done
  for f in "$repo"/assets/sounds/*.oga; do put 644 "$f" "$share/sounds/$(basename "$f")"; done
  for f in "$repo"/assets/emoji/*; do put 644 "$f" "$share/emoji/$(basename "$f")"; done
  # Browser extension: Chrome's policy points here (sudo scripts/install-browser-policy.sh, once).
  put 644 "$repo/assets/browser-ext/dist/luneo.crx" "$share/browser/luneo.crx"
  sed "s|file:///usr/share/luneo/browser/|file://$share/browser/|" "$repo/assets/browser-ext/dist/update.xml" > "$work/update.xml"
  put 644 "$work/update.xml" "$share/browser/update.xml"
  # App theme templates (rendered by luneod into ~/.local/state/luneo/theme).
  sync_tree "$repo/assets/templates" "$share/templates"
  [ ! -d "$share/backgrounds" ] || { [ -n "$dry" ] && echo "would remove $share/backgrounds"; } || rm -rf "$share/backgrounds"
  for d in "$repo"/assets/themes/*/backgrounds; do
    for f in "$d"/*; do put 644 "$f" "$share/themes/$(basename "$(dirname "$d")")/backgrounds/$(basename "$f")"; done
  done
  for f in "$repo"/assets/themes/*/theme.toml; do
    put 644 "$f" "$share/themes/$(basename "$(dirname "$f")")/theme.toml"
  done
  [ ! -d "$share/omarchy" ] || { [ -n "$dry" ] && echo "would remove $share/omarchy"; } || rm -rf "$share/omarchy"

  # A home with spaces: systemd takes the program and the whole assignment in double quotes.
  q=; [[ $bin != *[[:space:]]* ]] || q='"'
  sed -e "s|^ExecStart=.*|ExecStart=$q$bin/luneod$q|" \
      -e "/^ExecStart=/a Environment=${q}LUNEO=$bin/luneo$q" \
      "$repo/contrib/systemd/luneod.service" > "$work/luneod.service"
  put 644 "$work/luneod.service" "$unitdir/luneod.service"

  # WhatsApp's link: luneod starts it while WhatsApp is on (and restarts one whose program was replaced).
  sed "s|^ExecStart=/usr/bin/luneo-wa|ExecStart=$q$bin/luneo-wa$q|" "$repo/contrib/systemd/luneo-wa.service" > "$work/luneo-wa.service"
  put 644 "$work/luneo-wa.service" "$unitdir/luneo-wa.service"

  # Speech to text for dictation (B-061): only where FastFlowLM is installed; enabled once the NPU
  # can lock memory (luneo doctor says what is missing).
  if command -v flm >/dev/null; then
    sed -e "s|^ExecStart=/usr/bin/flm|ExecStart=$(command -v flm)|" \
        "$repo/contrib/systemd/luneo-stt.service" > "$work/luneo-stt.service"
    put 644 "$work/luneo-stt.service" "$unitdir/luneo-stt.service"
  fi
fi

if [ -n "$wm" ]; then
  put 755 "$rel/luneo-wm" "$bin/luneo-wm"
  put 755 "$repo/contrib/session/luneo-session" "$bin/luneo-session"
  # A home with spaces: systemd and desktop entries take the program in double quotes.
  q=; [[ $bin != *[[:space:]]* ]] || q='"'
  sed "s|^ExecStart=/usr/bin/luneo-wm|ExecStart=$q$bin/luneo-wm$q|" "$repo/contrib/session/luneo-wm.service" > "$work/luneo-wm.service"
  put 644 "$work/luneo-wm.service" "$unitdir/luneo-wm.service"
  put 644 "$repo/contrib/session/luneo-wm-shutdown.target" "$unitdir/luneo-wm-shutdown.target"
  case $stats in
    on) printf '[Service]\nEnvironment=LUNEO_WM_STATS=1\n' > "$work/stats.conf"
        put 644 "$work/stats.conf" "$unitdir/luneo-wm.service.d/stats.conf" ;;
    off) gone "$unitdir/luneo-wm.service.d/stats.conf"; gone "$unitdir/luneo-wm.service.d" ;;
  esac
  # Root-owned files: staged here, copied by the sudo lines below.
  sed -e "s|^Exec=.*|Exec=$q$bin/luneo-session$q|" -e "s|^TryExec=.*|TryExec=$bin/luneo-wm|" \
      "$repo/contrib/session/luneo.desktop" > "$work/luneo.desktop"
  put 644 "$work/luneo.desktop" "$staged/wayland-sessions/luneo.desktop"
  put 644 "$repo/contrib/portal/luneo.portal" "$staged/xdg-desktop-portal/portals/luneo.portal"
  put 644 "$repo/contrib/portal/luneo-portals.conf" "$staged/xdg-desktop-portal/luneo-portals.conf"
fi

# The unit files are in place; reload always, so nothing restarts from a stale unit (a running luneo-wm keeps
# running either way).
systemctl_user daemon-reload
if [ -n "$core" ]; then
  if [ -f "$unitdir/luneo-stt.service" ] && [ "$(ulimit -l)" = unlimited ]; then
    systemctl_user enable --now luneo-stt.service
  fi
  systemctl_user stop luneod-dev.service 2>/dev/null || true
  systemctl_user enable luneod.service
  if [ -n "$restart" ]; then
    systemctl_user restart luneod.service
  else
    echo "luneod not restarted (--no-restart): \`luneo restart-wm\` or the next login starts the new one"
  fi

  if [ -n "$sys" ] && command -v claude >/dev/null && claude mcp get luneo >/dev/null 2>&1; then
    claude mcp remove -s user luneo >/dev/null
    claude mcp add -s user luneo -- "$bin/luneo" mcp >/dev/null
  fi
  [ -z "$sys" ] || systemctl --user --no-pager status luneod.service | head -5

  if [ ! -e /etc/opt/chrome/policies/managed/zz-luneo-dev.json ] && [ ! -e /etc/opt/chrome/policies/managed/luneo.json ]; then
    echo "note: browser tabs as apps need Chrome's policy, once: sudo $repo/scripts/install-browser-policy.sh" >&2
  fi

  # luneo-lock refuses to lock without its PAM service (system file, needs root).
  if ! cmp -s "$repo/pam/luneo" /etc/pam.d/luneo; then
    echo "warning: /etc/pam.d/luneo is missing or differs; the lock screen won't lock. Install it with:" >&2
    echo "  sudo install -m644 $repo/pam/luneo /etc/pam.d/luneo" >&2
  fi
fi

if [ -n "$wm" ]; then
  lines=()
  for e in "${sysfiles[@]}"; do
    src=$staged/${e%%:*} dst=${e#*:}
    # In a dry run the staged file may not exist yet: compare with what it would hold.
    [ -f "$src" ] || src=$work/$(basename "$src")
    [ -f "$src" ] || src=$repo/contrib/portal/$(basename "$dst")
    # A file a package owns belongs to the package: no hint to overwrite it.
    owned "$dst" && continue
    cmp -s "$src" "$dst" || lines+=("  sudo install -Dm644 $(printf %q "$staged/${e%%:*}") $(printf %q "$dst")")
  done
  if [ ${#lines[@]} -gt 0 ]; then
    echo "The luneo session needs these system files (login manager entry, portal backend); copy them with:"
    printf '%s\n' "${lines[@]}"
  fi
  # The login entry is for every user of this machine, but starts this user's ~/.local/bin/luneo-session.
  for d in "$HOME" "$HOME/.local" "$bin"; do
    [ -d "$d" ] || continue
    if [ -n "$(find "$d" -maxdepth 0 -perm /022)" ]; then
      echo "warning: $d is writable by others: whoever can write there controls what the 'luneo' login entry starts (chmod go-w $(printf %q "$d"))" >&2
    fi
  done
  if [ -n "$(find "$HOME" -maxdepth 0 -perm /005)" ]; then
    echo "note: the 'luneo' login entry is single-user: other users who pick it would start your $bin/luneo-session" >&2
  fi
fi
