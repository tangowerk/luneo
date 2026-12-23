# M5b: AI natural-language input (2026-12-02)

> History. Since 2026-12-23 the AI is an app (`apps/ai`): the service `luneo-mind` talks to the providers and keeps the
> conversations, the window `luneo-ai` shows them, luneod (`crates/luneod/src/ai`) keeps the tools, confirmations and undo.

Typing `<` in the palette switches to AI mode: the rest of the line is a request in natural
language ("mach leiser", "switch to lunar and mute the mic"), Enter sends it. The list area
becomes the conversation; follow-ups keep the context until the palette closes.

## Pieces
- **Providers** (`config.rs`, `[ai]`): named providers `[ai.providers.<name>]` with `type`
  (`openai`: chat completions for OpenAI, Ollama, llama.cpp, OpenRouter, the Spark gateway …;
  `anthropic`: Messages API), `url`, `model`, `key` (look up an API key) and `effort`
  (Anthropic `output_config.effort`). `ai.provider` picks the active one (palette setting
  "AI provider: …", undoable). `ai.mode` = `auto` (default) or `plan`, `ai.max_rounds` (6),
  `ai.max_tokens` (2048), and per OpenAI-type provider an optional `temperature`.
- **Keys** (`ai/secret.rs`): Secret Service items with `service=luneo provider=<name>`,
  read lazily on the first request and kept in the worker's memory; set via the palette
  setting "AI key: <name>" (masked input, Ctrl+V pastes) or
  `secret-tool store --label="luneo: <name>" service luneo provider <name>`. Never in
  luneo.toml, the journal or IPC events.
- **Worker** (`ai/worker.rs`): one thread started on first use; ureq with native-tls (system
  OpenSSL, system roots), streamed replies, text deltas batched every 40 ms, a generation
  counter cancels stale requests. Results come back through a calloop channel.
- **Adapters** (`ai/llm.rs`): provider-neutral messages (user, assistant with tool calls,
  tool results) → OpenAI or Anthropic bodies; SSE parsers for both. Anthropic: version header
  `2026-10-21`, prompt caching on the system prompt (tools + system), thinking blocks passed
  back unchanged, server-side fallback (`fallbacks: "default"`) on the models that support it.
- **Requests** (`ai/mod.rs`): system prompt (static: rules + config keys) and per request a
  compact desktop snapshot (time, monitors, workspaces, windows with addresses, audio,
  brightness, battery/network, settings). Tools: 11 registry actions (audio, brightness,
  config, workspace, window focus/move/close, app launch, clear items) with portable schemas
  (`$ref` inlined, `format` dropped), plus read tools `desktop_state` and `find_apps`.
  `app_launch` also accepts an app name.
- **Execution**: calls run in order; reversible ones at once inside one journal group per
  request (`journal.rs` groups: never coalesced with older entries; `undo` reverts a whole
  group); an irreversible call pauses the request and shows "Confirm: <effect>" (Enter runs
  it, Esc skips it and the rest). `auto` continues with the results while the model called a
  read tool or a call failed (≤ max_rounds); `plan` always stops after one call.
- **Palette**: `<` entry ("Ask the AI", provider · model in the detail); AI view with the
  last 4 turns bottom-anchored (question muted, steps • / ×, answer wrapped), rows "Confirm"
  or "Undo this request", footer with state and provider. Esc cancels a running request,
  then closes. The input shows an "AI" label instead of the `<`.
- **CLI / IPC**: `luneo ask [--dry-run] [--new] <text>` (headless session, prints steps and
  answer; irreversible calls are skipped there), actions `ai.ask` / `ai.cancel`, events
  `ai.step` / `ai.done`, `introspect.ai`. `panel.snapshot` also renders the AI view
  (`palette-ai-<theme>.pam`) when a conversation exists.

## Measurements
Dev instance without Hyprland events (`-E HYPRLAND_INSTANCE_SIGNATURE=`), mock provider:
18.8 MB PSS after start, 19.2 MB after a request (5 threads incl. `luneo-ai`); 0 wakeups of
the main and AI threads over 10 s idle. Of the start value 2.7 MB are `libLLVM.so.23.1`,
which Mesa's `libvulkan_radeon.so` now links (not luneo code; was not mapped in M5a,
verify); libcrypto/libssl add ~0.6 MB.

- **Keyboard**: key repeat for all luneo surfaces (sctk `get_keyboard_with_repeat`, timer only
  while a key is held); before M5b there was no repeat at all (the author's finding).

## Live results (Spark llm-fast, qwen3.6-35b-uncensored via the gateway)
`scripts/ai-phrases.sh`: first run 6–7/10 (calls as text, one call per reply, no launch of a
running app); with `parallel_tool_calls`, the text-call fallback, `temperature = 0` (12/12
stable repeats vs 10/12 without) and prompt tweaks: 10/10, 0.6–1.3 s per request. Still weak:
"arrange the windows evenly" (no layout action yet) is answered with a workaround (moving a
window) instead of `cannot_do`; undo reverts it.

Latency: 0.3–0.9 s for an answer without actions, dominated by generation (~30 tokens for a
call at ~88 tok/s) and the per-request desktop snapshot. A warm-up when `<` is typed (1-token
request caching the static prefix) was built, measured (no difference within the noise:
535–707 ms vs 375–867 ms) and removed again.

## Tests
- Unit: request bodies and stream parsing for both APIs (incl. thinking blocks, split tool
  JSON, errors), portable tool schemas, journal groups, `[ai]` validation.
- Mock server (both APIs, canned tool calls): multi-step plan, read tool → second round,
  irreversible skipped headless, real run + one undo reverting brightness and theme.
- `scripts/ai-phrases.sh`: 10 DE/EN phrases as dry runs against the real provider.
