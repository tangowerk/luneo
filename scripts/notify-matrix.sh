#!/usr/bin/env bash
# Spec conformance matrix for luneod's notification server (org.freedesktop.Notifications 1.2
# + KDE inline reply). Runs against $DBUS_SESSION_BUS_ADDRESS; use a private bus while another
# daemon owns the real one:
#   scripts/notify-matrix.sh --bus      start a private bus + luneod-dev on it (prints the address)
#   DBUS_SESSION_BUS_ADDRESS=… scripts/notify-matrix.sh
# luneo CLI calls go to the running luneod (whichever owns the Wayland display).
set -u
N=org.freedesktop.Notifications
P=/org/freedesktop/Notifications
LUNEO=${LUNEO:-$(dirname "$0")/../target/release/luneo}

if [ "${1:-}" = --bus ]; then
    sock=$XDG_RUNTIME_DIR/luneo-test-bus
    dir=/tmp/luneo-notify-test
    mkdir -p "$dir/state"
    [ -f "$dir/luneo.toml" ] || printf '[notify]\nsound = false\n' >"$dir/luneo.toml"
    systemd-run --user --unit=luneo-testbus -q dbus-daemon --session --nofork --address="unix:path=$sock"
    sleep 0.3
    systemd-run --user --unit=luneod-dev --slice=session-graphical.slice -q \
        -E DBUS_SESSION_BUS_ADDRESS="unix:path=$sock" -E LUNEO_CONFIG="$dir/luneo.toml" -E XDG_STATE_HOME="$dir/state" \
        "$(realpath "$(dirname "$0")/../target/release/luneod")"
    echo "export DBUS_SESSION_BUS_ADDRESS=unix:path=$sock"
    echo "stop: systemctl --user stop luneod-dev luneo-testbus"
    exit 0
fi

pass=0 fail=0
ok() { echo "ok   $1"; pass=$((pass + 1)); }
bad() { echo "FAIL $1${2:+: $2}"; fail=$((fail + 1)); }
check() { if eval "$2"; then ok "$1"; else bad "$1" "${3:-}"; fi; }
call() { gdbus call --session --dest $N --object-path $P --method "$N.$1" -- "${@:2}" 2>&1; }
# notify APP REPLACES SUMMARY BODY ACTIONS HINTS TIMEOUT → id
notify() { call Notify "$1" "$2" "" "$3" "$4" "$5" "$6" "$7" | sed -nE 's/^\(uint32 ([0-9]+),\)$/\1/p'; }
item() { "$LUNEO" --json items | jq -c --arg id "n$1" '.[] | select(.id == $id)'; }
mon=$(mktemp)
dbus-monitor --session "type='signal',interface='$N'" >"$mon" 2>/dev/null &
mp=$!
trap 'kill $mp 2>/dev/null; rm -f "$mon"' EXIT
sleep 0.3
# One line per signal: "member=X uint32 a uint32 b" / "… string "s""
sigs() { awk '/^signal/{if(l)print l; match($0,/member=[A-Za-z]+/); l=substr($0,RSTART,RLENGTH); next} {$1=$1; l=l" "$0} END{if(l)print l}' "$mon"; }
has_sig() { sleep 0.15; sigs | grep -qF "$1"; }

info=$(call GetServerInformation)
check "server information" '[[ $info == *"luneo"*"1.2"* ]]' "$info"
caps=$(call GetCapabilities)
for c in actions body body-markup body-hyperlinks persistence sound inline-reply; do
    check "capability $c" '[[ $caps == *"'"'$c'"'"* ]]' "$caps"
done

id=$(notify matrix 0 "Hello" "plain <b>bold</b> &amp; more" '[]' '{}' -1)
check "notify returns an id" '[ -n "$id" ] && [ "$id" -gt 0 ]' "$id"
it=$(item "$id")
check "item in the panel" '[[ $(jq -r .title <<<"$it") == Hello ]]' "$it"
check "markup stripped in body" '[[ $(jq -r .body <<<"$it") == "plain bold & more" ]]' "$it"

id2=$(notify matrix "$id" "Hello again" "" '[]' '{}' -1)
check "replaces_id keeps the id" '[ "$id2" = "$id" ]' "$id2"
check "replace updates content" '[[ $(item "$id" | jq -r .title) == "Hello again" ]]'
check "replace sends no close" '! has_sig "NotificationClosed uint32 $id "'

call CloseNotification "$id" >/dev/null
check "CloseNotification removes" '[ -z "$(item "$id")" ]'
check "closed reason 3" 'has_sig "NotificationClosed uint32 $id uint32 3"'
r=$(call CloseNotification 99999)
check "closing an unknown id is no error" '[[ $r == "()" ]]' "$r"

id=$(notify matrix 4242 "Unknown replace" "" '[]' '{}' -1)
check "replacing an unknown id gives a new one" '[ -n "$id" ] && [ "$id" != 4242 ]' "$id"
"$LUNEO" item rm "n$id" >/dev/null
check "user dismiss: reason 2" 'has_sig "NotificationClosed uint32 $id uint32 2"'

id=$(notify matrix 0 "Expires" "" '[]' '{}' 400)
sleep 0.8
check "expire_timeout removes" '[ -z "$(item "$id")" ]'
check "expired: reason 1" 'has_sig "NotificationClosed uint32 $id uint32 1"'

id=$(notify matrix 0 "Actions" "" '["default","Open","yes","Yes","no","No"]' '{}' 0)
it=$(item "$id")
check "actions listed (default separate)" '[[ $(jq -c "[.notif.actions[].key]" <<<"$it") == "[\"yes\",\"no\"]" && $(jq .notif.default_action <<<"$it") == true ]]' "$it"
"$LUNEO" run notify.invoke id="n$id" action=yes --yes >/dev/null
check "ActionInvoked yes" 'has_sig "ActionInvoked uint32 $id string \"yes\""'
check "invoked non-resident closes (reason 2)" 'has_sig "NotificationClosed uint32 $id uint32 2"'

id=$(notify matrix 0 "Resident" "" '["default","Open"]' '{"resident": <true>}' 0)
"$LUNEO" run notify.invoke id="n$id" --yes >/dev/null
check "ActionInvoked default" 'has_sig "ActionInvoked uint32 $id string \"default\""'
check "resident stays after invoke" '[ -n "$(item "$id")" ]'
"$LUNEO" run notify.dismiss id="n$id" >/dev/null

r=$("$LUNEO" run notify.invoke id="n$id" action=bogus --yes 2>&1)
check "unknown action rejected" '[[ $r == *"no notification"* || $r == *"no action"* ]]' "$r"

id=$(notify matrix 0 "Progress" "" '[]' '{"value": <int32 30>}' 0)
check "value hint" '[[ $(item "$id" | jq .notif.value) == 30 ]]'
notify matrix "$id" "Progress" "" '[]' '{"value": <int32 70>}' 0 >/dev/null
check "value update in place" '[[ $(item "$id" | jq .notif.value) == 70 ]]'
"$LUNEO" run notify.dismiss id="n$id" >/dev/null

id=$(notify matrix 0 "Low" "" '[]' '{"urgency": <byte 0>}' 0)
check "low urgency kept" '[[ $(item "$id" | jq -r .notif.level) == low ]]'
check "low: no toast" '! "$LUNEO" --json introspect | jq -e ".ui.toasts | index(\"n$id\")" >/dev/null'
id=$(notify matrix 0 "Critical" "" '[]' '{"urgency": <byte 2>}' 0)
check "critical is urgent" '[[ $(item "$id" | jq -r .urgency) == urgent ]]'
"$LUNEO" run notify.dismiss app=matrix >/dev/null

id=$(notify matrix 0 "Chat" "" '[]' '{"x-kde-reply-placeholder-text": <"Answer…">}' 0)
check "inline reply offered" '[[ $(item "$id" | jq -r .notif.reply) == "Answer…" ]]'
"$LUNEO" run notify.reply id="n$id" text="hi there" --yes >/dev/null
check "NotificationReplied" 'has_sig "NotificationReplied uint32 $id string \"hi there\""'

a=$(notify matrix 0 "Sync 1" "" '[]' '{"x-canonical-private-synchronous": <"vol">}' 0)
b=$(notify matrix 0 "Sync 2" "" '[]' '{"x-canonical-private-synchronous": <"vol">}' 0)
check "synchronous tag replaces" '[ "$a" = "$b" ] && [[ $(item "$a" | jq -r .title) == "Sync 2" ]]' "$a $b"
"$LUNEO" run notify.dismiss app=matrix >/dev/null

id=$(notify matrix 0 "Transient" "" '[]' '{"transient": <true>, "urgency": <byte 0>}' -1)
sleep 0.3
check "transient without toast leaves at once" '[ -z "$(item "$id")" ]'

# Images (M6b): avatar vs preview, raw pixels, limits, decoding.
img=$(mktemp -d)
magick -size 96x96 xc:'#36c' "$img/avatar.png"
magick -size 1600x900 gradient:'#2a6'-'#135' "$img/shot.jpg"
printf '<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"><rect width="10" height="10" fill="red"/></svg>' >"$img/logo.svg"
printf 'not an image' >"$img/broken.png"
truncate -s 40M "$img/huge.png" # sparse, beyond the 32 MB limit
has_img() { item "$1" | jq -e ".notif.image | $2" >/dev/null; }
no_img() { item "$1" | jq -e '.notif.image == null' >/dev/null; }
px='[byte 255,0,0,255, 0,255,0,255, 0,0,255,255, 255,255,255,128]'
id=$(notify matrix 0 "Avatar" "" '[]' "{\"image-path\": <\"$img/avatar.png\">}" 0)
check "small image-path: avatar" 'has_img $id ".avatar and .w == 96"'
id=$(notify matrix 0 "Shot" "" '[]' "{\"image-path\": <\"file://$img/shot.jpg\">}" 0)
check "large file:// jpeg: preview" 'has_img $id "(.avatar | not) and .w == 1600 and .h == 900"'
id=$(notify matrix 0 "Raw" "" '[]' "{\"image-data\": <(2, 2, 8, true, 8, 4, $px)>}" 0)
check "image-data: raw avatar" 'has_img $id ".avatar and .w == 2"'
id=$(notify matrix 0 "Raw old name" "" '[]' "{\"image_data\": <(2, 2, 8, true, 8, 4, $px)>}" 0)
check "image_data (1.1 name)" 'has_img $id ".w == 2"'
id=$(notify matrix 0 "Raw legacy" "" '[]' "{\"icon_data\": <(2, 2, 8, true, 8, 4, $px)>}" 0)
check "icon_data (legacy)" 'has_img $id ".w == 2"'
id=$(notify matrix 0 "Raw bad stride" "" '[]' "{\"image-data\": <(2, 2, 4, true, 8, 4, $px)>}" 0)
check "image-data with a short stride is ignored" 'no_img $id'
id=$(notify matrix 0 "Svg" "" '[]' "{\"image-path\": <\"$img/logo.svg\">}" 0)
check "svg image-path: avatar" 'has_img $id ".avatar"'
id=$(notify matrix 0 "Icon name" "" '[]' '{"image-path": <"dialog-information">}' 0)
check "icon name in image-path: avatar" 'has_img $id ".avatar"'
id=$(notify matrix 0 "Broken" "" '[]' "{\"image-path\": <\"$img/broken.png\">}" 0)
check "broken file: no image" 'no_img $id'
id=$(notify matrix 0 "Huge" "" '[]' "{\"image-path\": <\"$img/huge.png\">}" 0)
check "file over 32 MB: no image" 'no_img $id'
id=$(notify matrix 0 "Missing" "" '[]' "{\"image-path\": <\"$img/nope.png\">}" 0)
check "missing file: no image" 'no_img $id'
id=$(notify matrix 0 "Remote" "" '[]' '{"image-path": <"https://example.com/a.png">}' 0)
check "remote URL: no image" 'no_img $id'
id=$(notify matrix 0 "App icon" "" '[]' "{\"image-path\": <\"$img/avatar.png\">}" 0)
"$LUNEO" run panel.snapshot dir="$img/snap" >/dev/null # draws everything once: images load
sleep 1
st=$("$LUNEO" --json introspect | jq -c .images)
check "images decoded, none failed" 'jq -e ".held >= 7 and .failed == 0 and .pending == 0" <<<"$st" >/dev/null' "$st"
raw=$(jq .raw <<<"$st")
"$LUNEO" run notify.dismiss app=matrix >/dev/null
sleep 0.2
st=$("$LUNEO" --json introspect | jq -c .images)
check "raw images are freed with their notifications" '[ "$raw" -ge 3 ] && [ "$(jq .raw <<<"$st")" = 0 ]' "$raw → $st"
rm -rf "$img"

id=$(notify-send -p -a matrix -u normal "notify-send" "via libnotify" 2>&1)
check "notify-send works" '[ -n "$(item "$id")" ]' "$id"
"$LUNEO" run notify.dismiss all=true >/dev/null

echo "$pass passed, $fail failed"
[ "$fail" = 0 ]
