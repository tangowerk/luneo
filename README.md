# luneo

A desktop layer for Arch Linux + Hyprland: OSD, command palette, info panel, notifications,
lock, window management and AI actions in one small Rust daemon. Goals: low memory (the whole
layer well below 50 MB PSS), no wakeups while idle, one consistent style, every change undoable.

**Status: experimental.** The renderer, the OSD, the daemon skeleton (IPC, actions with undo,
config, Hyprland/PipeWire/brightness sources) and the info panel (top strip + column, toasts,
marker, hot corners; battery/network/VPN via UPower and NetworkManager, high load via kernel PSI)
the command palette (apps, windows, actions, settings, calculator, shell, web search) and AI
input (`<` in the palette: natural language → actions, one undo per request; OpenAI-compatible
and Anthropic endpoints) exist; notifications and lock are next. Not ready for daily use.

## Layout
- `crates/render`: Vulkan renderer (SDF shapes, glyph atlas for small text, GPU vector text),
  presenting its own dmabufs with explicit sync. All `unsafe` Vulkan code lives here.
- `crates/luneod`: the daemon (one calloop loop for Wayland, IPC, Hyprland, PipeWire, udev) and `osd-demo`.
- `crates/luneo`: the command line interface.
- `crates/proto`: IPC types (JSON lines over a Unix socket).
- `spike/`, `mockups/`, `docs/`: measurement references, style mockups, analysis and results.

## Build
Needs Rust (2024 edition), `shaderc` (glslc), `clang` (pipewire-rs bindings), and the PipeWire,
libudev, libdbus and libxkbcommon development files (part of the regular Arch packages).

```sh
cargo build --release --workspace
target/release/luneod &          # or: contrib/systemd/luneod.service
target/release/luneo volume +    # see `luneo --help`
target/release/luneo undo
```

Runs on Hyprland ≥ 0.55 (Lua config) with a Vulkan driver.

## CLI
```
luneo volume [+|-|+N|-N|N|mute|unmute|toggle]   luneo brightness [+|-|+N|-N|N]
luneo theme ember|lunar|glass                   luneo set osd.timeout_ms 900
luneo panel [toggle|show|hide] [pointer]        luneo item "Title" body=… kind=needs urgency=urgent
luneo palette [toggle|show|hide]                luneo ask [--dry-run] [--new] "mach leiser"
luneo items [clear]                             luneo item rm <id> | item rm source=<s>
luneo run <action> key=value … [--dry-run] [--yes]
luneo undo | journal | actions | introspect | subscribe [prefix …]
```

Config: `~/.config/luneo/luneo.toml` (reloaded on save; settings and `luneo set` keep comments).

AI provider (any OpenAI-compatible endpoint or the Anthropic API; keys live in the Secret
Service, set them with the palette setting "AI key: <name>" or `secret-tool`):
```toml
[ai]
provider = "local"

[ai.providers.local]
type = "openai"                       # or "anthropic"
url = "http://localhost:8080/v1"
model = "qwen3"
key = false                           # true: look up service=luneo provider=local
temperature = 0
```

Panel and palette binds (Hyprland Lua; luneo will generate these later):
```lua
hl.bind("SUPER + SUPER_L", hl.dsp.exec_cmd("luneo panel"), { release = true })  -- tap Super
hl.bind("SUPER + N", hl.dsp.exec_cmd("luneo panel"))
hl.bind("SUPER + K", hl.dsp.exec_cmd("luneo palette"))
```

## License
GPL-3.0-only, see `LICENSE`.
