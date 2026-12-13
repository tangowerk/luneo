# Sourced by the guest scripts: which guest instance this is. Several guests can run side by side
# (one per worktree), each with its own files, units, test output and Wayland display.
#
# The name comes from $LUNEO_GUEST_NAME, else from .luneo-guest-name in the checkout (written by
# scripts/worktree.sh), else it is empty: the default guest of the main checkout. Sets
#   GUEST_NAME  the name ("" for the default guest), exported for luneo mcp --guest and helpers
#   SFX         "-NAME" or ""; appended to folder, unit, output and socket names
# Expects REPO to be set.
GUEST_NAME=${LUNEO_GUEST_NAME-}
if [ -z "$GUEST_NAME" ] && [ -f "$REPO/.luneo-guest-name" ]; then
    GUEST_NAME=$(tr -d ' \n' < "$REPO/.luneo-guest-name")
fi
case "$GUEST_NAME" in
*[!a-z0-9]*) echo "guest name '$GUEST_NAME': only a-z and 0-9" >&2; exit 2 ;;
esac
SFX=${GUEST_NAME:+-$GUEST_NAME}
LUNEO_GUEST_NAME=$GUEST_NAME
export LUNEO_GUEST_NAME
