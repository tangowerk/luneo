#!/bin/sh
# Worktrees for parallel development: one lasting git worktree per lane, next to the main checkout,
# each with its own branch, target/ and guest desktop, and a Claude Code session that can only reach
# that guest.
#
#   scripts/worktree.sh add LANE        create ../luneo-LANE on branch lane/LANE (from main), or
#                                       repair an existing one
#   scripts/worktree.sh start LANE [BRIEF]
#                                       open a terminal with a Claude Code session named
#                                       luneo-LANE in it (auto mode); BRIEF is a file the session
#                                       is told to read first; WORKER_MODEL=sonnet (or any
#                                       claude --model value) picks the model, default: claude's own
#   scripts/worktree.sh sync LANE       rebase lane/LANE onto main (in its worktree)
#   scripts/worktree.sh list            worktrees, branches, commits ahead of/behind main, guests
#   scripts/worktree.sh remove LANE     remove the worktree (refuses with uncommitted changes;
#                                       the branch stays)
#
# LANE is a-z/0-9 (e.g. a, b, c). Inside a worktree:
#   - CLAUDE.md and notes/ are symlinks to the main checkout's (KC-private, never committed);
#   - .luneo-guest-name holds LANE, so scripts/guest.sh and scripts/wm-guest.sh start the guest
#     "LANE" (own output LUNEO-TEST-guest-LANE, units, files) and never touch another lane's;
#   - the Claude Code MCP servers `luneo` and `luneo-guest` (.mcp.json, overriding the user's)
#     both point at that guest: a worker session cannot act on the user's desktop.
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
MAIN=$(git -C "$REPO" worktree list --porcelain | sed -n '1s/^worktree //p')
LUNEO_BIN=${LUNEO_BIN:-$HOME/.local/bin/luneo}

lane_dir() { echo "$(dirname "$MAIN")/luneo-$1"; }

check_lane() {
    case "${1:-}" in
    '' | *[!a-z0-9]*) echo "lane name: a-z and 0-9 only" >&2; exit 2 ;;
    esac
}

# Paths git must ignore in every worktree (info/exclude is shared by all of them).
exclude() {
    ex=$(git -C "$MAIN" rev-parse --git-common-dir)/info/exclude
    case "$ex" in /*) ;; *) ex=$MAIN/$ex ;; esac
    for p in .luneo-guest-name notes CLAUDE.md DISPATCH.md HANDOFF.md briefs/ .mcp.json .claude/settings.local.json; do
        grep -qxF "$p" "$ex" || echo "$p" >> "$ex"
    done
}

# Gives the worktree's Claude Code sessions the guest-only MCP servers. Not `claude mcp add -s
# local`: Claude Code keys a worktree's local settings by the main checkout, so that would change
# the main session's servers too. A project .mcp.json (overrides the user scope) and its approval
# in the worktree's own .claude/settings.local.json stay inside the worktree.
claude_setup() {
    python3 - "$1" "$2" "$LUNEO_BIN" <<'PY'
import json, os, sys
d, lane, binary = sys.argv[1:]
srv = {"type": "stdio", "command": binary, "args": ["mcp", "--guest"], "env": {"LUNEO_GUEST_NAME": lane}}
with open(os.path.join(d, ".mcp.json"), "w") as f:
    json.dump({"mcpServers": {"luneo": srv, "luneo-guest": srv}}, f, indent=2)
os.makedirs(os.path.join(d, ".claude"), exist_ok=True)
sp = os.path.join(d, ".claude", "settings.local.json")
s = json.load(open(sp)) if os.path.exists(sp) else {}
s["enableAllProjectMcpServers"] = True
with open(sp, "w") as f:
    json.dump(s, f, indent=2)
PY
}

case "${1:-}" in
add)
    check_lane "${2:-}"
    lane=$2
    dir=$(lane_dir "$lane")
    branch=lane/$lane
    exclude
    if [ ! -d "$dir" ]; then
        if git -C "$MAIN" show-ref --verify --quiet "refs/heads/$branch"; then
            git -C "$MAIN" worktree add "$dir" "$branch"
        else
            git -C "$MAIN" worktree add -b "$branch" "$dir" main
        fi
    fi
    ln -sfn "$MAIN/CLAUDE.md" "$dir/CLAUDE.md"
    ln -sfn "$MAIN/notes" "$dir/notes"
    echo "$lane" > "$dir/.luneo-guest-name"
    claude_setup "$dir" "$lane"
    echo "lane $lane: $dir on $branch (guest '$lane'); build there with cargo build --release --workspace"
    ;;
start)
    check_lane "${2:-}"
    lane=$2
    dir=$(lane_dir "$lane")
    [ -d "$dir" ] || { echo "no worktree for lane $lane (scripts/worktree.sh add $lane)" >&2; exit 1; }
    prompt=
    if [ -n "${3:-}" ]; then
        brief=$(realpath "$3")
        [ -f "$brief" ] || { echo "no briefing $brief" >&2; exit 1; }
        prompt="Read $brief and work on it as described there."
    fi
    # A script, so the command line is not quoted through Hyprland's exec.
    run=$dir/target/.worker-start.sh
    mkdir -p "$dir/target"
    # Absolute path: programs Hyprland starts don't have ~/.local/bin on PATH.
    claude=$(command -v claude) || { echo "claude not found on PATH" >&2; exit 1; }
    model=
    if [ -n "${WORKER_MODEL:-}" ]; then
        case $WORKER_MODEL in *[!A-Za-z0-9.-]*) echo "bad WORKER_MODEL" >&2; exit 1 ;; esac
        model=" --model $WORKER_MODEL"
    fi
    {
        echo '#!/bin/sh'
        printf 'cd %s\n' "$dir"
        printf 'export PATH=%s\n' "$PATH"
        if [ -n "$prompt" ]; then
            printf "exec %s -n luneo-%s%s --permission-mode auto '%s'\n" "$claude" "$lane" "$model" "$prompt"
        else
            printf 'exec %s -n luneo-%s%s --permission-mode auto\n' "$claude" "$lane" "$model"
        fi
    } > "$run"
    chmod +x "$run"
    # The terminal starts in the worktree, so luneod puts it on that project's island.
    term=${WORKER_TERMINAL:-kitty}
    hyprctl dispatch "hl.dsp.exec_cmd(\"$term --title luneo-$lane --directory $dir $run\")" >/dev/null
    echo "started session luneo-$lane in $dir"
    ;;
sync)
    check_lane "${2:-}"
    git -C "$(lane_dir "$2")" rebase main
    ;;
list)
    git -C "$MAIN" worktree list | while read -r path head ref; do
        [ "$path" = "$MAIN" ] && continue
        lane=$(cat "$path/.luneo-guest-name" 2>/dev/null || echo '?')
        ahead=$(git -C "$MAIN" rev-list --count "main..$head" 2>/dev/null || echo '?')
        behind=$(git -C "$MAIN" rev-list --count "$head..main" 2>/dev/null || echo '?')
        dirty=$(git -C "$path" status --porcelain | grep -c . || true)
        guest=
        [ -f "$XDG_RUNTIME_DIR/luneo-guest-$lane/wd" ] && guest=hyprland
        [ -f "$XDG_RUNTIME_DIR/luneo-wm-guest-$lane/wd" ] && guest="$guest${guest:+,}wm"
        printf '%-4s %-36s %-12s +%s -%s dirty:%s guest:%s\n' \
            "$lane" "$path" "$ref" "$ahead" "$behind" "$dirty" "${guest:--}"
    done
    ;;
remove)
    check_lane "${2:-}"
    dir=$(lane_dir "$2")
    # The symlinks, .mcp.json and .luneo-guest-name are excluded: they don't count as changes.
    git -C "$MAIN" worktree remove "$dir"
    echo "removed $dir (branch lane/$2 kept)"
    ;;
*)
    sed -n '2,22p' "$0"
    exit 2
    ;;
esac
