# M7b: polkit agent and the way back to Omarchy

## Polkit agent

- **luneod** (`crates/luneod/src/polkit.rs`) registers on the system bus as the authentication
  agent of the graphical session (`RegisterAuthenticationAgent`, subject `unix-session` from
  logind's `User.Display`). Only polkitd's unique name may call it (sender check). Requests are
  queued (at most 8 waiting); `CancelAuthentication` drops a queued one or ends the dialog
  (SIGTERM). A polkitd restart (`NameOwnerChanged`) cancels everything and registers again.
  Registration fails harmlessly while another agent holds the session
  (`luneo --json introspect | jq .polkit` shows the error).
- **Dialog**: `luneo-lock --polkit` (same binary as the lock, own short-lived process: the
  password never enters luneod). Request as one JSON line on stdin (cookie, user names, message,
  action id, program, output). It connects to `/run/polkit/agent-helper.socket` (polkit ≥ 126,
  socket-activated root helper; setuid exec only as a fallback, not available on the author's machine),
  writes user name and cookie, then relays PAM: `PAM_TEXT_INFO` / `PAM_ERROR_MSG` lines show in
  the status area, `PAM_PROMPT_ECHO_OFF` enables the field. polkitd learns the result from the
  helper; luneod answers polkitd's call when the dialog exits (`ok` → return, else `Cancelled`).
- **UI**: centred card on the focused monitor over a dimmed output, exclusive keyboard; title,
  message (wrapped, ≤ 4 lines), program (pkexec's command line or the subject's cmdline), action
  id, user (Tab cycles when several identities are allowed; groups are expanded to members, the
  current user first), password field, error + info lines, key hint. Fingerprint follows PAM
  serially (`/etc/pam.d/polkit-1`: pam_fprintd before the password). A password typed during the
  fingerprint phase is kept and sent once PAM asks. A wrong password starts a new conversation
  (PAM order again: fingerprint first). Esc cancels.
- Not dumpable (`PR_SET_DUMPABLE=0`) outside `--demo`; the password lives in the fixed-capacity,
  wiped `Secret` buffer and goes from there to the helper socket.

Testing without root: `LUNEO_POLKIT_HELPER_SOCKET=<sock> luneo-lock --polkit --demo` uses a fake
helper (honoured only with `--demo`); `--polkit --snapshot DIR` renders the states. A real test
needs `LUNEO_POLKIT_PROCESS=<pid>` in luneod's environment (registers for one process, e.g. a
test terminal running `pkexec true`) or the switch below.

## Measurements (2026-12-02)

| What | Result |
|---|---|
| luneod with the agent module (not registered: Omarchy's agent holds the session) | 20.7 MB PSS, 4 threads (idle wakeups 1.2/s came from Hyprland title events of the busy terminal, not measured in isolation) |
| dialog (`--polkit --demo`, GPU, 2 outputs present, one surface) | 13.4 MB PSS, 3 threads, 0 context switches / 10 s while waiting |
| fake-helper run | finger info → timeout error → prompt; wrong password → new conversation; password typed early is sent on the prompt → `ok`, exit 0; Esc → `cancelled`, exit 1 |

## Lock redirect

Omarchy's `omarchy-system-lock` (menu, SUPER+CTRL+L default bind) calls `omarchy-shell lock lock`,
and `/usr/share/omarchy/bin` comes first in the PATH of the shell and its scripts, so a
`~/.local/bin` shadow script would never run. Instead the user plugin `luneo.lock`
(`contrib/omarchy/luneo.lock`, installed to `~/.local/share/luneo/omarchy/`) serves the shell IPC
target `lock` with `luneo lock`, like `kc.osd` serves `osd`; `omarchy.lock` gets disabled.

## Switch (after the author's acceptance; manual, backup first)

```sh
ts=$(date +%Y%m%d-%H%M%S)
cp ~/.config/omarchy/shell.json ~/.config/omarchy/shell.json.luneo-bak-$ts
cp -r ~/.local/share/luneo/omarchy/luneo.lock ~/.config/omarchy/plugins/
# shell.json: add "omarchy.polkit" and "omarchy.lock" to disabledPlugins, { "id": "luneo.lock" } to plugins
hyprctl dispatch 'hl.dsp.exec_cmd("omarchy-restart-shell")'
systemctl --user restart luneod     # registers once Omarchy's agent is gone
luneo --json introspect | jq .polkit
```

## Restore

`luneo uninstall --restore [--dry-run] [--yes]` (`crates/luneo/src/restore.rs`): fixed list,
each step only if still needed, overview + confirmation, works from a TTY (`hyprctl --instance 0`).
Edits `shell.json` and `autostart.lua` as text (the rest stays byte for byte, validated as JSON
before writing, previous file saved as `*.luneo-restore-<time>`); idle timers come from the oldest
`shell.json.luneo-bak-*`. Dry run on the author's machine (2026-12-02): luneod off; plugins
omarchy.notifications on; idle.lock 1200 s, screensaver 900 s; hypridle back in autostart.lua;
omarchy-sleep-lock on; start hypridle; reload Hyprland + restart the shell.

## Security review (fresh agent, 2026-12-02)

No high findings. Fixed: forged unicast `NameOwnerChanged` could switch the agent off (now only
accepted from `org.freedesktop.DBus`); the program line came from the subject's rewritable argv
(now pkexec's `command_line` or "requested by <exe path>"); a dialog without exit callback
(no pidfd) would never answer polkitd (now refused; the result is the exit code, stdout is no
longer read); answers are capped at 510 bytes (helper reads with fgets into 512); Tab is ignored
while the helper checks; `LUNEO_POLKIT_PROCESS` only in debug builds. Restore: writes through
symlinks and keeps permissions, edits only top-level keys, uncomments only the hypridle line
directly after luneo's comment. Kept: password not mlocked (as in the lock screen);
`hyprctl --instance 0` from a TTY assumes a single Hyprland instance.
