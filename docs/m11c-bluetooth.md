# M11c – Bluetooth

Decisions: SPEC 2026-12-05 (M11c Bluetooth). Mockup: `mockups/m11c/`.

## Places
- **Quick settings tile** "Bluetooth":
  - Shows off / on / the connected device with battery (+n).
  - Filled while the adapter is on; Enter opens the mode.
- **Panel mode** `bluetooth` (`luneo panel bluetooth`, menu entry, tile):
  - Power row first.
  - "Paired" devices (status, battery, busy state).
  - "Nearby" devices that tell a name. Nameless LE beacons are hidden; they are most of what a search finds.
  - "Search for devices" once a search ended.
  - Enter disconnects / connects / pairs. Pairing asks "Enter again", like every irreversible action.
  - Tab offers connect/disconnect, trusted, forget, pair.
- **Search** while the mode is open, at most 2 min. Started by an agent (`bluetooth.discover`), it is not tied to the panel.
- **Full palette**: paired devices are entries (tag BLUETOOTH); Enter connects or disconnects.
- **Toasts**:
  - connected / disconnected, with battery;
  - pairing or connect failures;
  - battery low at ≤ 20 % (again at ≤ 10 %), critical.
- **Pairing question** in the approval popup (`approve.rs`, B-215; it has the keyboard):
  - Confirm code, authorise, type PIN, type passkey (an incomplete one is not accepted).
  - Shows the code to type on the device (with the typed-digit count).
  - Esc rejects, or cancels the pairing.

## Backend (`crates/luneod/src/bluetooth.rs`)
- Own system-bus connection in calloop.
- BlueZ signals mark the state dirty; one `GetManagedObjects` re-read follows after 200 ms.
- Pair, Connect, Disconnect, Powered and discovery are sent without blocking. Replies are matched by serial, so BlueZ can call the agent while `Pair` waits.
- Agent:
  - registered as `KeyboardDisplay` and requested as the default agent.
  - Calls are accepted only from bluetoothd's unique name.
  - `AuthorizeService` is granted only for paired devices.
- After a successful pair the device is trusted and connected.
- Power on lifts an rfkill soft block first (`/dev/rfkill`, writable through uaccess). A `Blocked` reply unblocks and retries.
- Actions:
  - `bluetooth.power`, `bluetooth.connect`, `bluetooth.disconnect` and `bluetooth.trust` are reversible.
  - `bluetooth.pair` and `bluetooth.forget` are irreversible.
  - `bluetooth.discover` is read-only.
  - The `device` parameter takes a name, a unique part of one, or an address.
- Introspect: `luneo --json introspect | jq .bluetooth`.

## As built (2026-12-05)
- Adapter found, agent registered.
- Search found 13 devices nearby, all nameless here.
- Discovery cost luneod 10 ms CPU in 30 s.
- Pss_Anon 6.9 MB (+0.3).
- Snapshot `card-bluetooth-<theme>.pam`.
- The author paired an Xbox Wireless Controller (first try `AuthenticationCanceled` after 6 s, second ok; trusted, connected, battery 81 %) and AirPods.
- Audio outputs: Bluetooth sinks were hidden by the route filter (fixed in cf89a76; the author confirmed AirPods as output).
- Not tested by Claude (no device of the author's paired yet; the dialog takes the keyboard):
  - pairing with a real device (the questions themselves are tested with a stand-in BlueZ);
  - connect/disconnect toasts;
  - battery values.
