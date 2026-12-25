#!/bin/sh
# Several features at once: each has its own checkout in worktrees/ of the main one, its own branch, target/, test
# desktop and Claude Code session. Finished work lands in main by one command.
#
#   scripts/work.sh new NAME [BRIEF]   checkout worktrees/NAME on branch work/NAME (from main; an existing one is
#                                      repaired) and a terminal with a Claude Code session in it; BRIEF is a file the
#                                      session reads first. NO_SESSION=1: only the checkout.
#                                      WORKER_MODEL=… picks its model
#   scripts/work.sh land [NAME]        brings committed work into main: rebase, build, all tests, fast-forward,
#                                      install, look at luneod for 10 s. One at a time. Nothing is pushed.
#   scripts/work.sh install            installs main as it is (after a landing that could not install)
#   scripts/work.sh list               checkouts, commits ahead of and behind main, changes, running test desktops
#   scripts/work.sh remove NAME        removes the checkout and its branch; refuses while work in it hasn't landed
#
# NAME is a-z/0-9 (podcasts, tray); `land` finds it by itself inside the checkout. In a checkout:
#   - CLAUDE.md, SPEC.md, PROGRESS.md (also those in apps/* and crates) and notes/ are links to the main checkout's:
#     private, never committed; new, land and remove stop when one has become a file of its own;
#   - .luneo-guest-name holds NAME: scripts/wm-guest.sh starts the test desktop "NAME" and touches no other;
#   - the MCP servers `luneo` and `luneo-guest` (.mcp.json) both reach that test desktop, never the user's.
set -eu

REPO=$(cd "$(dirname "$0")/.." && pwd)
MAIN=$(git -C "$REPO" worktree list --porcelain | sed -n '1s/^worktree //p')
GITDIR=$(git -C "$MAIN" rev-parse --absolute-git-dir)
LUNEO_BIN=${LUNEO_BIN:-$HOME/.local/bin/luneo}

die() { echo "work.sh: $*" >&2; exit 1; }

# Sets name, dir and branch.
pick() {
    name=${1:-}
    [ -n "$name" ] || [ "$REPO" = "$MAIN" ] || name=$(cat "$REPO/.luneo-guest-name" 2>/dev/null || true)
    case "$name" in
    '' | *[!a-z0-9]*) echo "work.sh: a name of a-z and 0-9, please" >&2; exit 2 ;;
    esac
    dir=$MAIN/worktrees/$name
    branch=work/$name
}

ours() { git -C "$MAIN" worktree list --porcelain | grep -qxF "worktree $dir"; }

# Paths git must ignore in every checkout (info/exclude is shared by all of them).
exclude() {
    for p in /worktrees/ .luneo-guest-name /notes CLAUDE.md SPEC.md PROGRESS.md .mcp.json .claude/settings.local.json; do
        grep -qxF "$p" "$GITDIR/info/exclude" || echo "$p" >> "$GITDIR/info/exclude"
    done
}

# The private notes, as links to the main checkout's.
link_notes() {
    ln -sfn "$MAIN/notes" "$dir/notes"
    for f in "$MAIN"/*.md "$MAIN"/crates/*.md "$MAIN"/apps/*/*.md; do
        case ${f##*/} in CLAUDE.md | SPEC.md | PROGRESS.md) ;; *) continue ;; esac
        [ -f "$f" ] && [ -d "$dir/$(dirname "${f#"$MAIN"/}")" ] && ln -sfn "$f" "$dir/${f#"$MAIN"/}"
    done
    return 0
}

# Notes in the checkout that are files of their own instead of links: what is written there never
# reaches the main checkout and goes with the worktree. `sed -i` does that to a link (it writes a new
# file and renames it over the link), a new note made in the worktree is one too.
own_notes() {
    find "$1" \( -name target -o -name .git -o -path "$1/notes" \) -prune -o -type f \( -name CLAUDE.md -o -name SPEC.md -o -name PROGRESS.md \) -print
    if [ -d "$1/notes" ] && [ ! -L "$1/notes" ]; then echo "$1/notes"; fi
    return 0
}

# Copies equal to the main checkout's file become links again; stops when one has something of its own.
check_notes() {
    left=$(own_notes "$dir" | while IFS= read -r f; do
        main=$MAIN/${f#"$dir"/}
        if [ -f "$f" ] && cmp -s "$f" "$main"; then
            ln -sfn "$main" "$f"
            echo "linked again: ${f#"$dir"/}" >&2
        elif [ -e "$main" ]; then
            echo "  diff '$main' '$f'"
        else
            echo "  only here: '$f'"
        fi
    done)
    [ -z "$left" ] && return 0
    {
        echo "work.sh: notes in $name are files of their own, not links to the main checkout's:"
        echo "$left"
        echo "Bring what is new into the main checkout's file, then: ln -sfn MAIN_FILE WORKTREE_FILE"
        echo "(sed -i makes such copies: use sed -i --follow-symlinks)"
    } >&2
    exit 1
}

guests() {
    for d in "$XDG_RUNTIME_DIR"/luneo-wm-guest*; do
        [ -f "$d/wd" ] && d=${d##*/luneo-wm-guest} && echo "${d#-}" | sed 's/^$/main/'
    done
    return 0
}

# One landing or installation at a time, for as long as this script runs.
lock() {
    exec 9> "$GITDIR/luneo-land.lock"
    flock -n 9 || { echo "another landing runs; waiting for it"; flock 9; }
}

# Installs the build in $1, unless a test desktop runs: a restart of luneod would take its screen away.
install_from() {
    g=$(guests | tr '\n' ' ')
    if [ -n "$g" ]; then
        echo "NOT installed: test desktops run (${g% }). Once they are stopped: scripts/work.sh install"
        return 0
    fi
    # Installed last: $GITDIR/luneo-installed. A new version of luneo_wm_v1 needs the new luneo-wm first.
    # Until that luneo-wm (its pid, kept in luneo-wm-pending) is gone, every later install leaves luneod alone too:
    # a new luneod against the old luneo-wm dies.
    last=$(cat "$GITDIR/luneo-installed" 2>/dev/null || true)
    wmpid=$(pgrep -o -x -u "$(id -u)" luneo-wm || true)
    opt=
    if [ -n "$last" ] && ! git -C "$MAIN" diff --quiet "$last" main -- protocols/luneo-wm-v1.xml; then
        opt=--no-restart
        echo "$wmpid" > "$GITDIR/luneo-wm-pending"
    elif [ -n "$wmpid" ] && [ "$(cat "$GITDIR/luneo-wm-pending" 2>/dev/null || true)" = "$wmpid" ]; then
        opt=--no-restart
    else
        rm -f "$GITDIR/luneo-wm-pending"
    fi
    (cd "$1" && scripts/install-user.sh --no-build $opt > "$GITDIR/luneo-install.log" 2>&1) || { tail -20 "$GITDIR/luneo-install.log"; die "the installation failed"; }
    git -C "$MAIN" rev-parse main > "$GITDIR/luneo-installed"
    if [ -n "$opt" ]; then
        echo "installed; luneod and luneo-wm still run the old version. The user runs: luneo restart-wm"
        return 0
    fi
    sleep 10
    [ "$(systemctl --user show luneod -p NRestarts -p ActiveState | sort | tr '\n' ' ')" = "ActiveState=active NRestarts=0 " ] ||
        die "installed, but luneod is not well: journalctl --user -u luneod"
    echo "installed, luneod runs"
}

# Gives the worktree's Claude Code sessions the guest-only MCP servers. Not `claude mcp add -s
# local`: Claude Code keys a worktree's local settings by the main checkout, so that would change
# the main session's servers too. A project .mcp.json (overrides the user scope) and its approval
# in the worktree's own .claude/settings.local.json stay inside the worktree.
claude_setup() {
    python3 - "$1" "$2" "$LUNEO_BIN" <<'PY'
import json, os, sys
d, name, binary = sys.argv[1:]
srv = {"type": "stdio", "command": binary, "args": ["mcp", "--guest"], "env": {"LUNEO_GUEST_NAME": name}}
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
new)
    pick "${2:-}"
    brief=
    if [ -n "${3:-}" ]; then brief=$(realpath -e "$3"); fi
    exclude
    if ! ours; then
        [ ! -e "$dir" ] || die "$dir exists and is something else"
        if git -C "$MAIN" show-ref --verify --quiet "refs/heads/$branch"; then
            git -C "$MAIN" worktree add -q "$dir" "$branch"
        else
            git -C "$MAIN" worktree add -q -b "$branch" "$dir" main
        fi
    fi
    check_notes
    link_notes
    echo "$name" > "$dir/.luneo-guest-name"
    claude_setup "$dir" "$name"
    # Third-party crates are compiled once for all checkouts.
    if command -v sccache > /dev/null; then
        mkdir -p "$dir/.cargo"
        printf '[build]\nrustc-wrapper = "sccache"\n' > "$dir/.cargo/config.toml"
    fi
    echo "$dir on $branch, test desktop '$name'"
    [ -z "${NO_SESSION:-}" ] || exit 0
    prompt=
    [ -z "$brief" ] || prompt="Read $brief and work on it as described there."
    # A script, so the command line is not quoted through luneod's launch.
    run=$dir/target/.session.sh
    mkdir -p "$dir/target"
    # Absolute path: programs luneod starts may not have ~/.local/bin on PATH.
    claude=$(command -v claude) || die "claude not found on PATH"
    model=
    if [ -n "${WORKER_MODEL:-}" ]; then
        case $WORKER_MODEL in *[!A-Za-z0-9.-]*) die "bad WORKER_MODEL" ;; esac
        model=" --model $WORKER_MODEL"
    fi
    case "$dir$claude$prompt" in *"'"*) die "a path with a quote" ;; esac
    {
        echo '#!/bin/sh'
        printf "cd '%s'\n" "$dir"
        printf "export PATH='%s'\n" "$PATH"
        if [ -n "$prompt" ]; then
            printf "exec '%s' -n luneo-%s%s --permission-mode auto '%s'\n" "$claude" "$name" "$model" "$prompt"
        else
            printf "exec '%s' -n luneo-%s%s --permission-mode auto\n" "$claude" "$name" "$model"
        fi
    } > "$run"
    chmod +x "$run"
    # The terminal starts in the checkout, so luneod knows its project.
    term=${WORKER_TERMINAL:-kitty}
    luneo launch -- "$term --title luneo-$name --directory $dir $run" >/dev/null
    echo "session luneo-$name started"
    ;;
land)
    pick "${2:-}"
    ours || die "no checkout for $name"
    dirty() { [ -n "$(git -C "$1" status --porcelain)" ]; }
    if dirty "$dir"; then die "$dir has changes that aren't committed"; fi
    check_notes
    lock
    if dirty "$MAIN" || [ "$(git -C "$MAIN" branch --show-current)" != main ]; then
        die "$MAIN must be on main without uncommitted changes"
    fi
    old=$(git -C "$MAIN" rev-parse main)
    [ "$(git -C "$MAIN" rev-list --count "main..$branch")" != 0 ] || die "$branch has nothing new"
    # Already on top of main: as it is (a rebase would flatten a merge, such as a moved-in repo's history).
    git -C "$dir" merge-base --is-ancestor main HEAD || git -C "$dir" rebase -q main || { git -C "$dir" rebase --abort; die "conflicts with main: run git rebase main in $dir, solve them, land again"; }
    log=$dir/target/land.log
    mkdir -p "$dir/target"
    step() { echo "$1 …"; shift; (cd "$dir" && "$@") > "$log" 2>&1 || { grep -E '^error|FAILED|panicked' -A8 "$log" | head -60; tail -5 "$log"; die "nothing landed; all of it: $log"; }; }
    step "build" cargo build --release --workspace --locked
    step "tests" cargo test --release --workspace --locked
    step "checks" sh -c 'scripts/check-lock-release.sh target/release/luneo-lock target/release/luneo-wm && scripts/check-test-switches-release.sh target/release/luneo-wm target/release/luneod'
    [ "$(git -C "$MAIN" rev-parse main)" = "$old" ] || die "main moved meanwhile: land again"
    git -C "$MAIN" merge -q --ff-only "$branch"
    echo "landed in main: $(git -C "$MAIN" rev-list --count "$old..main") commit(s)"
    install_from "$dir"
    ;;
install)
    lock
    (cd "$MAIN" && cargo build --release --workspace --locked 2>&1 | tail -1)
    install_from "$MAIN"
    ;;
list)
    git -C "$MAIN" worktree list --porcelain | sed -n 's/^worktree //p' | while read -r path; do
        [ "$path" != "$MAIN" ] || continue
        name=$(cat "$path/.luneo-guest-name" 2>/dev/null || echo '?')
        guest=no
        if guests | grep -qxF "$name"; then guest=yes; fi
        notes=linked
        if [ -n "$(own_notes "$path")" ]; then notes=COPIES; fi
        printf '%-12s +%s -%s changed:%s desktop:%s notes:%s  %s\n' "$name" "$(git -C "$path" rev-list --count main..HEAD)" \
            "$(git -C "$path" rev-list --count HEAD..main)" "$(git -C "$path" status --porcelain | grep -c . || true)" "$guest" "$notes" "$path"
    done
    ;;
remove)
    pick "${2:-}"
    ours || die "no checkout for $name"
    if guests | grep -qxF "$name"; then die "its test desktop runs: scripts/wm-guest.sh stop in $dir"; fi
    [ "$(git -C "$MAIN" rev-list --count "main..$branch")" = 0 ] || die "$branch has commits that aren't in main"
    check_notes
    # Refuses with uncommitted changes. The links and .mcp.json are excluded: they don't count.
    git -C "$MAIN" worktree remove "$dir"
    git -C "$MAIN" branch -q -d "$branch"
    echo "removed $dir and $branch"
    ;;
*)
    sed -n '2,22p' "$0" | sed 's/^# \{0,1\}//'
    exit 2
    ;;
esac
