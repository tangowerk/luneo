# M3b: daemon skeleton (2026-12-02)

`luneod` runs everything on one calloop loop: Wayland (renderer, OSD), the IPC socket, the
Hyprland event socket, the PipeWire loop fd, a udev monitor, the config inotify watch and signals.

## Pieces
- **IPC** (`crates/proto`, `ipc.rs`): JSON lines on `$XDG_RUNTIME_DIR/luneo-$WAYLAND_DISPLAY.sock`,
  `{"id","method","params"}` → `{"id","ok","result"|"error":{code,message}}`. Methods: `action.run`,
  `action.list`, `undo`, `journal`, `introspect`, `subscribe`, `config.reload`, `ping`. Each
  connection is a non-blocking source with its own line buffer (64 KiB cap) and output queue
  (writable source only while something is queued). A live socket is never taken over.
- **Actions** (`actions.rs`): `audio.volume`, `audio.mute`, `display.brightness`, `config.set`,
  `config.unset`, `workspace.focus` (reversible), `window.close` (irreversible), `osd.show`,
  `osd.hide` (read-only). Typed params with JSON schema (schemars). `dry_run` everywhere;
  irreversible actions without `confirm` answer `needs_confirmation` with the effect.
- **Journal** (`journal.rs`): append-only JSONL in `$XDG_STATE_HOME/luneo/journal.jsonl`; a record
  with the same seq replaces the older one (coalescing: same key within 2 s keeps the first
  inverse), `{"undo":seq}` removes. Compacted past 1 MiB (500 entries kept).
- **Config** (`config.rs`): `~/.config/luneo/luneo.toml` (`[theme] name`, `[theme.overrides]`,
  `[osd] timeout_ms, volume_step, brightness_step, external`), `deny_unknown_fields`, written with
  toml_edit (comments, order and the replaced value's trailing comment stay), atomic rename.
  inotify on the directory; an invalid file keeps the running config and is reported
  (stderr/journalctl, `config.error` event, `introspect`).
- **Hyprland** (`hypr.rs`): socket2 as a calloop source. `activewindow(v2)`, `windowtitlev2`,
  `workspacev2`, `focusedmonv2`, `urgent` patch the model; window/workspace/monitor structure
  events trigger one re-query 30 ms after the first. Layer events are ignored (they arrive in bursts
  from other shells and change nothing in the model). Reconnect with backoff up to 30 s. Dispatch
  is `dispatch <lua expr>` on the command socket (Hyprland wraps it in `hl.dispatch(…)`).
- **Audio** (`audio.rs`): pipewire-rs, loop fd in calloop. Default sink/source from the `default`
  metadata; volume read from node Props, set like WirePlumber on the device's active Route
  (`card.profile.device` comes from the node info, not the registry global), else on node Props.
  Percent is cubic. A value luneo sets stays *pending* until PipeWire confirms it (max 1 s): older
  echoes arriving meanwhile are ignored and the next step builds on the pending value (key repeat
  is faster than the round trip; without this the OSD jumped back).
- **Brightness** (`backlight.rs`): device by type (firmware > platform > raw), udev `backlight`
  events (the kernel emits one per sysfs write, so brightnessctl and idle dimming are seen), set via
  logind `Session.SetBrightness` (libdbus, connection per call; the sysfs file is root-only).
- **OSD** follows the focused monitor; a hidden surface on another output is recreated there.
  Shown for luneo actions and for external changes (`osd.external`), not for device switches.
- **Service**: `contrib/systemd/luneod.service` (graphical-session.target, Restart=on-failure,
  session-graphical.slice).

## Measurements (eDP-1, scale 1.25, `scripts/measure-luneod.sh`, IDLE=30)

| run | PSS | after OSD shown | threads | idle wakeups/s | idle CPU |
|---|---|---|---|---|---|
| full daemon (Hyprland, PipeWire, udev, IPC) | 14.2 MB | 16.5 MB | 4 | 0.53 / 5.43 | 0.03 % |
| same without Hyprland connection | 14.5 MB | 16.5 MB | 4 | 0.00 | 0.00 % |

- Threads: main, two radv disk-cache threads (as in M3a), PipeWire's `module-rt`.
- The wakeups with Hyprland are socket2 events, not timers: the active window (Claude Code's
  terminal) changes its title several times a second while it works. With a quiet desktop the
  count goes to 0; luneod itself has no idle wakeups (second row). Hyprland sends every event
  type to every listener, so unused events (`activelayout`, `screencast` …) still wake the loop.
- Key-repeat test (12 steps up and down, 30 ms apart): OSD values strictly monotonic after the
  pending fix.
- The author checked the media keys (temporary binds via `scripts/dev-binds.sh`): accepted after the
  pending fix.
