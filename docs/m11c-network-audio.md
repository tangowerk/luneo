# M11c – Network and audio quick settings

Decisions: SPEC 2026-12-05 (M11c network + audio, Claude's call while the author worked elsewhere).
Same pattern as Bluetooth (docs/m11c-bluetooth.md); no separate mockup.

## Quick settings tiles
- Tiles: Do not disturb, Stay awake, (Nightlight), Audio, Network, Bluetooth.
- **Enter** runs the tile. Audio, Network and Bluetooth open their mode in the main area.
- **Space** runs the tile's quick toggle:
  - Audio: mute the default output.
  - Network: Wi-Fi on/off.
  - Bluetooth: power.
  - Toggles without a mode (DND, stay awake) do the same on Space and Enter.
- Before this, Space never reached the tiles: it counted as typing and went to the search.
- **Audio tile**: "40 % · USB-C Audio …" or "muted · …".
- **Network tile**:
  - Shows "Wired", "SSID · ▂▄▆·", "Wi-Fi off" or "disconnected", plus " · VPN" while a VPN is up.
  - Filled while connected.
  - Comes from `sysbus` (already listening for the status line). Only the Wi-Fi switch is re-read when NetworkManager's own properties change.

## Audio mode (`luneo panel audio`, `panel_show mode=audio`)
- Three groups: Outputs, Inputs, Apps (streams playing sound). Each row has a volume bar and the percentage or "muted".
- Keys:
  - **←/→** changes the selected row's volume by `osd.volume_step`, with Shift by 1 %.
  - **Enter**: on a device that is not the default it makes it the default; on the default device and on apps it toggles mute.
  - **Tab** on a device: Make default, Mute, Volume 100 % / 50 %.
  - **Tab** on an app: Mute, Play on <output> (each output), Follow the default output (once pinned).
- The mode stays open after Enter. Rows refresh on PipeWire events and keep the selection.
- Backend (`audio.rs`):
  - Also binds `Stream/Output/Audio` nodes: app name, media name, icon.
  - Tracks links, to know which sink a stream plays on.
  - Reads the `target.object` metadata (pinned streams).
  - Volume and mute go through the route for card devices and through Props for streams and virtual devices.
  - Values set but not yet echoed are shown at once (`node_pending`), so key repeat builds on each step. Without this, two quick steps both started from the old value.
- Actions:
  - `audio.volume` and `audio.mute` take `device` (a sink or source by node name) or `app` (application name, a unique part of it, or the stream id).
  - New: `audio.input` (default source, `next`) and `audio.move` (app → output; without an output the app follows the default again). All reversible.
- `desktop_state` / introspect `.audio` has `inputs` and `streams`.

## Network mode (`luneo panel network`, `panel_show mode=network`)
- Rows:
  - The Wi-Fi row (on/off · interface) comes first.
  - "Connected": active connections.
  - "Saved": Wi-Fi with signal or "not in range", wired, VPN, "manual" when it doesn't connect by itself.
  - "In range": Wi-Fi networks without a saved connection, with a lock, signal bars and band.
- Enter:
  - Disconnects an active connection.
  - Connects a saved one.
  - Joins an open network.
  - On a secured network, asks for the password in the search field, masked like the API key. Enter connects; Ctrl+V pastes.
- Tab:
  - On a saved connection: Connect/Disconnect, "Connects by itself: on/off", Forget (deletes its password).
  - On a network in range: Join.
- Backend (`network.rs`):
  - Its own system-bus connection, quiet by default. It listens to NetworkManager signals only while the mode is open or an activation is followed (`listening` in introspect).
  - A read is one `GetManagedObjects` plus `GetSettings` per saved connection: at start, when the mode opens, and 250 ms after signals.
  - Rescans every 20 s while open.
  - Activations are followed through `Connection.Active.StateChanged`. A failure shows a toast ("wrong password?" for missing secrets, timeout …). A connection luneo created for a new network is deleted when it fails, so a wrong password isn't stored.
  - New Wi-Fi: `AddAndActivateConnection` with wpa-psk, sae or owe from the access point's flags. Enterprise and WEP networks are refused with a hint to nmtui.
  - The password lives in NetworkManager's system connection file, like nmcli.
  - Passwords never go through actions, so they stay out of the journal, the AI and MCP.
- Actions:
  - Reversible: `network.wifi`, `network.connect` (saved connections and open networks), `network.disconnect`, `network.autoconnect`.
  - Irreversible: `network.forget`.
  - Read-only: `network.scan`.
  - The `network` parameter takes a connection name or uuid, or an SSID in range (a unique part is enough).
- No polkit needed: NetworkManager grants network-control and settings.modify.system to the active local session (`nmcli general permissions`).

## As built (2026-12-05)
- Tested by Claude:
  - Audio:
    - Stream volume, mute and move to the Speaker sink and back, all with undo.
    - Volume of a non-default sink, with undo.
    - ←/← /← in the mode: 100 → 85.
    - The Tab menu of an app.
  - Network:
    - Dummy connection (`nmcli connection add type dummy`): connect, disconnect, autoconnect with undo.
    - Wi-Fi off/on through luneo with undo, and through nmcli; the tile follows.
    - Enter on a secured network opens the masked password field; Esc cancels.
    - Listening only while the mode is open.
- Not tested (needs the author):
  - Joining a real secured Wi-Fi with its password, including a wrong password → toast + connection deleted.
  - Forget: an irreversible action, which the author confirms on screen.
  - VPN rows (none configured).
- Measured after a restart:
  - luneod Pss_Anon 6.5 MB (Bluetooth: 6.9).
  - Own idle 0.03 wakeups/s.
  - Total PSS is ~100 MB because this radv touches ~78 MB of libLLVM in every Vulkan process. The unchanged `osd-demo` shows the same (max RSS 116 MB), so it isn't M11c (backlog).
- Snapshots: `card-audio-<theme>.pam`, `card-network-<theme>.pam`.
- Fixed along the way: B-090. A notification row that doesn't fit the feed is retried without its preview image, else dropped ("+N more"). Before, the image ran into the quick settings. The renderer got `Canvas::discard`.
