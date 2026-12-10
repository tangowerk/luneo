# B-115 Companion devices (2026-12-10)

A paired tablet (the luneo companion app, built in a separate repo) shows the desktop's state
and runs a few allowed actions over the network. Handoff H001 (version 2) and the app's
`docs/protocol.md` (`companion/1`, `state/1`) are the agreed interface.

## Split

- **luneod** provides the data: method `state` (schema `state/1`), events `state.<area>`,
  `media.art`, a journal origin for `action.run`/`undo`, and `companion.attach` to mark a
  connection as a device. luneod has no network code.
- **luneo-bridge** (own binary, `crates/bridge`) does everything on the network side: TLS,
  WebSocket, pairing, tokens, scopes, event filter, privacy cut. luneod starts it as a child
  while `[companion] enabled` (restarts it after a crash: 2, 5, 15, 30, 60 s) and stops it when
  the setting goes off. It dies with luneod (`PR_SET_PDEATHSIG`).
  The Unix socket checks no rights (same uid may do anything), so the bridge's allowlist is the
  only gate.

## Config

```toml
[companion]
enabled = false            # off: no bridge, no port
port = 4717                # TCP, WebSocket over TLS
listen = ["tailscale", "lan"]  # by source address; also "local" or a CIDR
notify_bodies = false      # notification texts to devices (app name and title always)
```

`listen` filters by the peer's address, not by interface (tailscale0 often appears late):
`tailscale` = 100.64.0.0/10 and fd7a:115c:a1e0::/48, `lan` = 10/8, 172.16/12, 192.168/16,
169.254/16, fc00::/7 (without Tailscale's range), fe80::/10. The socket binds `[::]` (dual stack).

## Pairing and devices

- `luneo companion pair [--read-only]` (runs `luneo-bridge pair`) asks luneod for port and
  listen, shows a QR code in the terminal (Unicode blocks) with
  `{"v":"companion/1","h":[hosts],"p":port,"fp":sha256 hex of the DER certificate,"c":8 digits}`,
  and waits until a device paired. The code is valid 5 minutes, once, and dropped after 5 wrong
  tries; Ctrl+C closes it at once. `--print` prints the pairing data as JSON and returns (tests).
- The app sends `companion.pair {code, name}` and gets `{device, token, scopes}`; the token is 32
  random bytes (base64url), stored only as SHA-256.
- Every connection starts with `companion.hello {device, token, protocol: "companion/1"}` →
  `{protocol, version, device, scopes}`. Before that only `ping`, `companion.pair` and
  `companion.hello` are answered; anything else or a failed hello → `unauthorized` and the
  connection closes.
- `luneo companion list [--json]`, `luneo companion revoke <device>`: revoke ends the device's
  connection at once (the bridge watches `devices.json` with inotify; measured 9 ms).
- Files in `$XDG_STATE_HOME/luneo/companion/` (0700): `devices.json`, `pairing.json` (code hash),
  `cert.pem`/`key.pem` (0600, self-signed P-256, 10 years). No keyring: the bridge must start
  without an unlocked keyring. CLI and bridge change the files under `flock` on `.lock`.

## Setup → Companion

The panel's Setup has a Companion page (`setup_companion.rs`, after Fingerprint): companion
devices on/off (`config.set companion.enabled`, undoable; off closes an open code), "Pair a
device" with ‹ full control | read only ›, and the paired devices (● connected from an address,
or last seen; Remove / Delete revokes and ends the connection at once). Pair runs
`luneo-bridge pair --print [--read-only]` and draws the QR code in the panel (dark modules on
white with a quiet zone, runs of a row as one rect), with the code, addresses, rights and a
countdown. While the code is open a 1 s timer checks `devices.json` for the new device, redraws
the countdown and closes the code (`luneo-bridge pair --close`) when it expires, on Esc / Close,
or as soon as the page isn't shown any more (other page, other mode, panel closed). Device
connects and disconnects redraw the page at once. Introspect `.setup.device.companion`
(`pairing.qr` holds the QR text), snapshot `card-setup-companion-<theme>.pam`.

mDNS (`_luneo-companion._tcp`) was dropped (2026-12-10): the app takes the addresses from the
QR code and has no discovery; a later reconnect after an address change would be the reason to
add it, on both sides.

## Scopes

| Scope | Allowed |
|---|---|
| (before hello) | `ping`, `companion.pair`, `companion.hello` |
| `read` | `companion.state` (→ luneod `state`), `subscribe` (only `state.`, `notify`, `items`, `lock`), `media.art`, `action.run notify.list` |
| `control` | `action.run` with `audio.volume`, `audio.mute`, `audio.output`, `audio.input`, `notify.dnd`, `workspace.focus`, `media.control`, `notify.dismiss`; `undo` |

Everything else → `forbidden` (also `confirm: true`). Error codes `forbidden`, `unauthorized` and
`expired` are in `luneo_proto::code`. Action params are luneo's own (`action.list`), e.g.
`audio.mute {target: "input"}` toggles, `audio.volume {target, delta: 5}`,
`media.control {cmd: "play-pause"}`.

A device connection's actions are journaled with origin `companion:<device>` (luneod forces it
for attached connections). `undo` from a device only works when the newest journal step is the
device's own (`nothing_to_undo` otherwise), so it never reverts something done at the desk.
`media.control` and `notify.dismiss` change nothing undoable and don't go into the journal.

## state/1

Areas: `agents {sessions [{id, name, project, phase, since}], asks}`, `media {player, status,
title, artist, art_id}` or null, `audio {output, input, outputs, inputs}`, `load {cpu, ram, gpu}`,
`system {battery, net, vpns, tailscale}`, `notify {dnd, live, items}`, `lock {state}`,
`capture {recording, paused, since}`. `phase` is working | needs_you | done | other; `since` in
Unix seconds; `project` is the last path part only; items carry no `target`. `art_id` is null
until the cover is available locally (file:// or downloaded); a later `state.media` brings it.
`media.art {art_id}` → `{art_id, mime, width, height, data}` (JPEG ≤ 512 px, base64, decoded
on a thread).

Events: luneod compares the areas only while someone subscribed to `state.*`, triggered by the
modules that own the data (`state::touch`: audio, media, agents, system bus, items/notify/lock/
capture broadcasts, dnd) and sent at most every 250 ms per area. The load meters are sampled
every 2 s only while someone subscribed to `state.load` (own meters, the card's keep theirs);
that tick also re-checks the other areas. Without subscribers nothing runs (`introspect
.state_events`).

## Bridge internals

One thread per connection (at most 16). TLS and WebSocket handshakes get 10 s, the hello 60 s.
After hello the thread opens its own luneod connection (`companion.attach {device, name,
addr}`), then sleeps in `poll` on WebSocket, luneod and a wake pipe: no timers; half-open TCP
ends through keepalive (60 s idle, 3 × 20 s). Requests are checked, `companion.state` becomes
`state`, subscriptions are narrowed to the allowed prefixes, `origin` is set and `confirm`
dropped; replies and events come back filtered (`policy::event`, `policy::result`): items without
`target`, bodies cut unless `notify_bodies`, `lock` reduced to `{state}`.

## Tests (guest, 2026-12-10)

`scripts/guest.sh` with `[companion] enabled = true, port = 4718, listen = ["local"]` in the
guest's `cfg/luneo.toml` (`guest.sh run` now sets the guest's `XDG_STATE_HOME`, so `luneo
companion …` there uses the guest's store). A Python client (websockets) checked: fingerprint,
unauthorized before hello and close, wrong code / reuse / 5 wrong tries, token not stored,
wrong token, hello and introspect devices, state/1 complete without targets or paths,
`state.audio` 249 ms after a device change (a PipeWire null sink instead of the real microphone),
`state.load` only while subscribed, only allowed events, mute + journal origin + undo, undo
refused over a desk step, forbidden for system/audio.move/window.close/config/introspect/mcp/
agent.permission/confirm, invalid_params for unknown fields, notification bodies cut in
state.notify and notify.list, media.art from a fake MPRIS player (800×600 → 512×384 JPEG),
read-only scope, revoke closes in 9 ms, port closed with `enabled = false`.

The app's own `tools/mock-bridge/selftest.py` toggles the real default microphone (`audio.mute
{target: "input"}`); in the guest that is KC's real PipeWire, so it was not run there.

Setup page (guest, 2026-12-10): QR drawn in the panel decodes to the pairing data (`zbarimg`
on a guest screenshot), a Python client pinned the fingerprint, paired and said hello; the device
showed as connected at once; Delete removed a connected device (its connection closed); read only
gave scopes `[read]`; Esc and closing the panel removed `pairing.json`; turning it off closed the
port, `luneo undo` started the bridge again.

## Open

- Pairing with the real tablet needs KC.
