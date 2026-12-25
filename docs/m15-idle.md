# M15 – Screensaver and idle settings (B-059)

## What
- **Synapse** screensaver (`crates/render/src/saver.rs`): a neural network on a flow field.
  Neurons fire (rate from *activity*), pulses run along curved fibres and trigger cascades;
  inhibitory neurons damp, *chaos* drives drift, weather, new connections and death/birth,
  *density* the number of neurons. Drawn with lines, rrects and shadows (glow), in the
  theme's colours (`Colors::of`, translucent themes are darkened to opaque), optional clock.
- **luneod** (`crates/luneod/src/saver.rs`): overlay layer `luneo-saver` per output,
  exclusive keyboard, first input ends it (700 ms grace for the key that showed it).
  Frame-callback pacing at `fps` / `fps_battery`; stops when no output takes frames (DPMS off).
  `luneo run system.screensaver`, introspect `.idle.screensaver`, snapshot `saver-<theme>.pam`.
- **Idle chain** (`idle.rs`): four ext-idle-notify timeouts (saver, lock, screen off, suspend)
  from `[idle.ac]` / `[idle.battery]`, re-created when the power source changes. Displays off
  through `hl.dsp.dpms`. Suspend goes through `lock::sleep`: suspend-then-hibernate with the
  `sleep-delay` helper when `hibernate_after_s` > 0 and the user decided (`sleepask.rs`, C-05:
  the key written in luneo.toml or luneo's sleep.conf present; else a plain suspend and one
  question after resume, again at most once a day when dismissed).
- **luneo-lock**: `--saver A,C,D,FPS,CLOCK --saver-after S [--saver-now]`; own idle notification
  for the delay, any key returns to the password field (typed characters count). `--demo`
  falls back to implicit sync without drm-syncobj (nested compositors), the real lock doesn't.
- **Setup → Idle** (`setup_idle.rs`): AC and battery times, lock before sleep, screensaver
  settings, "Show now".

## Config
```toml
[idle]
enabled = true
lock_before_sleep = true
[idle.ac]       # seconds, 0 = never
saver_after_s = 300
lock_after_s = 600
screen_off_after_s = 900
suspend_after_s = 36000
hibernate_after_s = 0
[idle.battery]  # missing fields: battery defaults
saver_after_s = 120
lock_after_s = 300
screen_off_after_s = 420
suspend_after_s = 900
hibernate_after_s = 7200
[screensaver]
activity = 65
chaos = 65
density = 50
fps = 30
fps_battery = 15
clock = true
```

## Tests
- Guest (`scripts/guest.sh`): saver over the desktop (~29 fps), dismiss by key, idle chain
  saver 30 s → displays off 60 s (saver stops painting), wake by key; luneo-lock `--demo` with
  saver now / after idle (needs the implicit-sync fallback in the guest); Setup → Idle keys,
  typed times, wrap-around, clicks on ‹ ›, Show now.
- Unit tests: simulation bounded + fires (render), config legacy fields + partial battery table,
  time grid wraps and never sticks, typed times.
- Rough cost in the guest: ~4 % of one core at 30 fps, 1600×900 (implicit sync, CPU waits).

## Pitfalls
- A displays-off (DPMS) nested Hyprland still shows frames, but dark: reset idle state before
  judging screenshots in the guest.
- ext-idle-notify v1 honours idle inhibitors; resumed comes only after idled.
- `toml` partial tables: `#[serde(default)]` on a struct fills missing fields from its own
  `Default`, so `[idle.battery]` needs its own deserializer (`battery_times`).

## Open
- Lock-screen saver on the real GPU (drm-syncobj path) not seen by Claude; the author uses it.
- Measurement on DP-2 (3440×1440 @ 100 Hz) and eDP-1; PSR: the saver commits on every output it
  covers (it is meant to).
