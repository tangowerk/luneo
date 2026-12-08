# The palette AI's eyes and hands (B-040, B-041, B-073; 2026-12-08)

## B-040: mouse, keyboard and accessibility for the palette's own AI

- The panel's Claude Code session (core MCP profile) now also gets `mouse` (click, move, drag,
  scroll), `keyboard` (press, type, wait), `ui` (accessibility) and `screen:wait`. Before, the
  palette AI refused them.
- First input call of a turn: the session's MCP connection gets a temporary grant named
  "luneo AI" (pointer chip, the user's input pausing the agent's, kill switch and idle watch all
  work as for external agents). The grant ends when the turn finishes or the conversation ends.
- Closing the panel ends the AI, so the card **steps aside** instead (`card::step_aside`: card and
  catcher unmapped, state kept) as soon as the AI clicks or types. It comes back with the answer
  (`card::come_back` from `ai::finish` / `ai::end`) and takes the keyboard again. Reading tools
  (`ui:tree`, `ui:find`, `screen:wait`) don't move it.
- `--dry-run` answers "dry run: … was not sent"; headless runs refuse input.
- Cost: the core tool list grows by ~8 KB (≈2k tokens per request).

## B-041: screenshots in the own tool loop (anthropic / openai providers)

- With a provider that sees images (`vision`, default yes for anthropic, no for openai) the tool
  list gains `screen_capture` and `screen_zoom` (the same tools external agents use), plus a short
  system prompt note: look only when the question is about what's on screen.
- The card steps aside before the grab (50 ms for Hyprland to drop it from the frame) and
  comes back at the end of the turn.
- The JPEG (long edge ≤ 1568 px) goes back inside the tool result:
  - Anthropic: `tool_result.content` = `[text, image(base64 jpeg)]`.
  - OpenAI chat completions: tool messages carry text only, so the images follow as one user
    message with `image_url` data URLs after that round's tool messages.
- Test without a real API: a mock Messages endpoint (SSE) that answers the first request with a
  `screen_capture` tool_use and the second (with an image in the tool_result) with text; guest
  provider `type = "anthropic"`, `url = "http://127.0.0.1:PORT"`, `key = false`.

## B-073: agent scrolling

Measured in the guest (GTK3 and GTK4 probes in Python, Chrome with a wheel-logging page, a kitty
window with SGR mouse reports):

| app | before (one frame with n clicks) | after (one frame per click) |
|---|---|---|
| GTK3 | dy 3 scrolled as far as dy 1 (87 px) | 87.6 px per click |
| GTK4 | 58.4 px per click | same |
| Chrome | 120 px per click | same (it merges the burst into fewer wheel events, same sum) |
| kitty | one mouse report per click | same |

`mouse:scroll` now sends each click as its own `axis_source` + `axis_discrete(±15, ±1)` + `frame`
(at most 100 per axis), like a real wheel.
