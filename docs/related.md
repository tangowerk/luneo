# Related projects

> History: researched while luneo ran on Hyprland. Since W9 (2026-12) luneo is its own Wayland
> session (luneo-wm); the Hyprland-specific points below no longer apply to luneo.

Researched 2026-12-02 from READMEs, docs and source (raw GitHub). Claims not read in source or docs are marked "(verify)".

## 1. Noctalia (v5): native C++ shell

- **Link:** https://github.com/noctalia-dev/noctalia (docs: https://docs.noctalia.dev/noctalia/). MIT, about 12k stars.
- **Stack:** v4 ran on Quickshell/QML (fork `noctalia-qs`, archived 2026-07-15). v5 (stable 5.0.1, 2026-09-03) is a ground-up **C++ rewrite** with no Qt or GTK: Wayland, EGL/GLES (`GlesRenderBackend`), Pango/Cairo text, Meson. Plugins are Luau with a static `plugin.toml` and **no sandbox** ("no permission broker, capability sandbox, consent prompt").
- **Process model:** one daemon that forks before IPC/D-Bus/render init. Poll-based `MainLoop` with `PollSource` per service (Wayland, D-Bus, inotify, timers), plus scene/UI/worker threads. One layer surface per panel. Frame callbacks only queue renders.
- **IPC:** `noctalia msg <command> [args]`. Unix socket `$XDG_RUNTIME_DIR/noctalia-$WAYLAND_DISPLAY.sock`. Requests are **plain text** (the client closes its write side, 64 KiB cap). The caller's cwd is prefixed with `\x1e`. Replies are free text, except `status` returns hand-built JSON. The read happens **on the main loop** with a 500 ms deadline. Separate sockets exist for dmenu mode and pixel streaming.
- **Compositor events:** `CompositorPlatform` with per-compositor runtimes. Hyprland: `.socket2.sock` lines split on `>>`, then a re-query (`j/...`) on `.socket.sock`. Niri: its IPC event stream. Generic fallback: `ext-workspace-v1`. Each plugin subscription opens **its own** compositor socket.
- **Config:** TOML with hot reload. GUI overrides go to `settings.toml` and internal state to `state.toml`, so the user's file is never rewritten. Hyprland templates ship as `apply.sh` and `undo.sh` pairs.
- **Memory:** v4.7 measured at about 517 MB PSS (by alpheus, see below). The v5 project claims "~6x less per monitor" (about 300 MB down to about 50 MB per monitor, an extrapolation; verify). No idle-wakeup figures were found.

## 2. amane: Rust shell framework

- **Link:** https://github.com/MystiaFin/amane (guide: https://mystiafin.github.io/amane). MIT, v0.1.2 "experimental". Example shell: https://github.com/MystiaFin/suzuha.
- **Stack:** Rust 2024 with sctk 0.21 (calloop feature), vello 0.11 + wgpu 30 (Vulkan), swash, zbus, libpulse, inotify. The user's shell is a Rust crate (`~/.config/amane/src/main.rs`). The `amane` CLI compiles and restarts it, and a failed build leaves the old shell running.
- **Process model:** a **single main thread with one calloop loop** for Wayland, the IPC socket and a wake ping. Each `Service` gets its own background thread (`listen()` / `update()` every `interval()`, restarted 5 s after a panic). The UI is immediate-mode: `Service::read()` records a dependency and dropping a `Write` guard marks the readers dirty, so only those windows redraw. Frame callbacks are requested only while animating. glibc is tuned so large decode buffers return to the OS.
- **IPC:** `$XDG_RUNTIME_DIR/amane.sock`. Wire format: name on line 1, then one argument per line, ended by EOF. The reply is a single string. Handlers are `fn(&[String]) -> String`, registered with `App::ipc("toggle-launcher", f)`. Every IPC call **redraws every window**, because a handler may change anything.
- **Compositor events:** Hyprland's listener thread reads socket2 and **re-fetches `j/workspaces` + `j/monitors` on every event line**, with no filtering by event type. It returns on EOF (no reconnect seen). Niri sends deltas, which amane merges into its own model.
- **Config:** Rust code (no runtime config). No memory or idle figures (the README only says "BBLAAAZZINGGLYY FAST").

## 3. Bioma ("living surfaces rather than a bar") on Genoma

- **Links:** shell https://github.com/AkusenArcade/Bioma (Luau, AUR `bioma-shell`, 1.0.0-beta.8x). Runtime https://github.com/AkusenArcade/Genoma (Rust, GPL-3.0, v0.1.28).
- **Stack:** Bioma left Quickshell at beta.61. Genoma is Rust (sctk 0.21 + calloop, wgpu 30 Vulkan-only, WGSL SDF primitives, glyphon, a vendored taffy for layout). The UI is **Luau with fine-grained signals** (`g.signal/computed/effect/watch`) and hot reload on save. Philosophy: "At rest the interface does not speak". Surfaces appear only when they have something to say, and motion must encode a live value. Genoma's README says: "A surface where no value changes requests no frame, runs no timer and evaluates no binding."
- **Process model:** the shell (`bioma`), lock (`bioma-lock`) and greeter are **separate processes**, "so a shell that falls over does not take the lock with it". A supervisor falls back to hyprlock/swaylock. Bioma also restarts itself when the pacman package version changes.
- **IPC:** `genoma ipc <target> <function> [args…]` → `$XDG_RUNTIME_DIR/genoma/<GENOMA_IPC>.sock`, with one socket per interface (shell and lock are separate). Request: NUL-terminated words, ended by EOF. Reply: a status byte (`0` answered, `1` refused) followed by text. A live socket is never stolen, and a stale one is taken over. The loop waits at most 500 ms for a caller. Built-in target `genoma tree` returns **every surface and node as JSON** (an inspector), and `highlight` marks a node. Keybinds, settings and scripts all go through this one entry point. Example targets: `actions run|list`, `audio up|down|set|mute`, `cell toggle`, `presets apply`.
- **Compositor events:** one model (windows, workspaces, focus) over niri `EventStream`, Hyprland socket2 and Umbriel snapshots, with an `ext-workspace` / foreign-toplevel fallback. On Hyprland, events are **triaged**. `activewindowv2`, `windowtitlev2` and `urgent` patch the model in place. Duplicate v1 events are ignored. Structural events (`openwindow`, `workspacev2`, `openlayer`/`closelayer` (reserved zones move windows), `fullscreen`, …) trigger one re-query. Dispatches are sent **in both tongues**: Lua `hl.dsp.*` first (Hyprland ≥ 0.55 with Lua config rejects the classic form), then classic. Bioma also writes the compositor's config: niri focus ring/rules plus a `bioma-binds.kdl` include, with `apply.sh` and `undo.sh` templates.
- **Config:** `config/default.json` is read-only, and the GUI writes `~/.config/bioma/override.json`. There is no hand-written config by design.
- **Figures:** the only one is in performance mode, 9.4% → 4.1% of a core with a game running (vitals sampled every 10 s). No memory figure.

## 4. hypruse: computer-use MCP for Hyprland

- **Link:** https://github.com/IlyasKhallouki/hypruse (PyPI/AUR `hypruse`, v0.15.x; registry `io.github.IlyasKhallouki/hypruse`). A different project with the same name exists, XLRC888/hypruse (verify).
- **Stack/process:** Python, a stdio MCP server with no network listener, running as the user. It shells out to `hyprctl -j` (one batched state call, about 20 ms), `grim`, `wtype` and `busctl`. It speaks raw Wayland for `zwlr_virtual_pointer_v1`, uses AT-SPI over D-Bus for accessibility trees, and waits on socket2 events (`wait_for`, `launch` waits for `openwindow`). Shell verbs share code with the MCP tools but skip the MCP import, so they start in a few hundred ms. The README notes a tool list costs "a few thousand tokens per session".
- **Tools:** `desktop` (one-call snapshot), `screenshot`/`zoom` (JPEG q90 by default, capped at 1568 px), `ui` (named controls with coordinates, 60 per page), `marks` (set-of-marks overlay), `click_ui`, `pointer`, `keyboard` (targets a window via `sendshortcut`, so no binds fire), `hypr`, `launch`, `binds`/`use_bind`, `sequence`, `wait_for`, `clipboard` (opt-in). Acting tools take `then: desktop|screenshot|ui|none` and return a fresh observation in the same call.
- **Safety:** **no undo**. Instead there are MCP client approval prompts (read-only tools allowlisted; pointer/keyboard/hypr/launch ask first), an activity beacon (`$XDG_RUNTIME_DIR/hypruse/state.json` shown in Waybar), a panic bind (`hypruse stop` releases held buttons), and env trust layers (`READONLY`, `CONFINE`, `AUTH_GUARD` on by default, `STRICT`, `DRYRUN`). A `JOURNAL` records calls, `replay` re-runs them, and input is refused while locked (`hyprctl locked`). Background mode puts agent windows on workspaces 99..90 and keeps the user's cursor and focus. The README explicitly warns about prompt injection through window titles and accessibility text. No memory figures.

## Reference figure: alpheus

https://github.com/mornepousse/alpheus is a Rust shell (bar, launcher, notifications, OSD). It reports PSS on release builds: about 12 MB for the whole daemon and "0 wake-ups at rest". Its comparison table: waybar+mako+swayosd ≈ 53 MB, HyprPanel ≈ 151, ashell+swaync ≈ 194, Noctalia 4.7 ≈ 517, Caelestia ≈ 730 MB. Its method is in `docs/measurements.md` (a headless sway memory test), which is worth reusing for luneo's measurements.

## Takeaways for luneo M3b

**IPC protocol shape**
- Keep JSON lines but make them **typed and correlated**: `{"id":n,"method":"action.run","params":{…}}` → `{"id":n,"ok":true,"result":…}` / `{"id":n,"ok":false,"error":{"code","message"}}`. All four projects use ad-hoc text (Noctalia: free text, amane: lines, Genoma: NUL words + status byte), which is fine for keybinds but poor for an AI or MCP client. Adopt Genoma's explicit **ok/refused status** and Noctalia's `status` JSON.
- **Never block the loop on a client.** Noctalia and Genoma both read requests on the main loop with a 500 ms deadline. In calloop, use a non-blocking per-connection source with a line buffer and a size cap (64 KiB, like Noctalia).
- Socket hygiene, from Genoma: if a live socket answers, don't steal it; take over a stale one. Name it per `WAYLAND_DISPLAY` (Noctalia) so nested or test sessions don't collide. Consider a **separate socket for the lock** process later (M7).
- Offer `subscribe` (already in SPEC) and an **introspection call** like Genoma's `genoma tree`: surfaces, state and the action list as JSON. This is the base for MCP, tests and debugging.
- Redraw only the readers of state a call actually changed (amane redraws everything on IPC). Map action effects to dirty surfaces.

**Action/undo model**
- None of the four has undo. hypruse relies on client approval, dry-run and a journal, and `then:` observations. luneo should combine the best of these: each action declares `reversible` plus a **risk/read-only class**. Read-only actions run freely. Irreversible ones need palette confirmation unless the policy allows them. Support `dry_run` (returns the planned effect and the inverse), a **journal** (JSONL in `$XDG_STATE_HOME`, rotated, like hypruse's 8 MiB cap), and `undo` popping the inverse from the journal.
- Have the action result carry `inverse` + a short `observation` (hypruse `then`), so the agent does not need a second round-trip.
- Config-writing actions should follow the **apply/undo pair** pattern (Noctalia/Bioma templates). Write overrides to a separate file (`settings.toml`/`override.json`), never into the author's hand-written TOML.
- Refuse input-like actions while locked (`hyprctl locked`, hypruse). Show agent activity visibly (an info panel marker, hypruse beacon) and add a panic action/bind.
- Treat window titles and notification text as untrusted input to the AI (prompt injection, hypruse).

**Event bus (Hyprland)**
- Copy Genoma's **triage**: `activewindowv2`, `windowtitlev2` and `urgent` patch state in place. Ignore duplicate v1 events. Structural events trigger one coalesced `j/` re-query (several events in one loop iteration = one query). Don't re-fetch on every line (amane).
- Include `openlayer`/`closelayer` (reserved zones), `configreloaded` and `monitoradded/removedv2`. Reconnect with backoff when socket2 hits EOF (amane just returns).
- Hyprland ≥ 0.55/0.56 with **Lua config** rejects classic dispatch strings. Try `hl.dsp.*` first and fall back to classic (Genoma). Omarchy 4.5 runs Hyprland 0.56 (verify which config form the author's install uses).
- Keep the socket2 reader as a calloop fd source on the main thread (luneo's SPEC). amane and Genoma use threads, but only luneo targets 0 idle wakeups with a single thread.

**MCP exposure**
- Build MCP later as a **thin adapter over the same action registry and socket** (hypruse's verbs = tools pattern). Keep the CLI usable without MCP, because a tool list costs tokens and CLI verbs cost none.
- Prefer semantic state (`desktop` snapshot, action list, introspection tree) over screenshots. Don't duplicate hypruse's pointer, a11y and screenshot input. Recommend it alongside luneo, and expose luneo's own surfaces and actions.

**Memory/idle**
- Confirmed patterns: frame callbacks only while animating, no frames for hidden surfaces (amane, Genoma), and allocator trimming after large decodes (amane's glibc tuning, verify the mechanism). Per-service threads (amane) and multi-threaded scenes (Noctalia) are what luneo avoids.
- Benchmark against alpheus (about 12 MB, 0 wakeups) and its method, not just Omarchy's 331 MB.
