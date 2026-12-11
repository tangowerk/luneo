# B-120: AI providers in Setup

Setup → AI (`crates/luneod/src/setup_ai.rs`) manages `[ai.providers]` without editing luneo.toml:

- **Providers:** one row per entry with its type (Claude Code, Anthropic API, local server,
  OpenAI-compatible), whether its API key is stored, and a ‹ model › chooser.
  - The model list comes from the provider: `GET {url}/models` (OpenAI type, the url includes
    `/v1`), `GET {url}/v1/models` with `x-api-key` (Anthropic). Claude Code offers sonnet/opus/haiku.
  - The list is fetched on a thread when a row is selected.
  - A provider added without a model gets the first one of its list.
- **Keys on a provider row:**
  - Enter runs a short test through `oneshot::ask_with` and shows the answer and its time.
  - Space or `d` makes it the default (`ai.provider`).
  - `m` types a model name by hand (when the provider gives no list, e.g. no keyring for its key).
  - `k` opens the panel's hidden input for the API key, which goes into the Secret Service
    (`service=luneo provider=<name>`).
  - Delete twice removes the provider. Functions that named it fall back to the default, and the
    key stays in the keyring.
- **Add a provider:** ‹ › chooses a preset (Ollama and llama.cpp on 127.0.0.1, Claude Code,
  Anthropic, OpenAI, Gemini through its OpenAI-compatible endpoint, Mistral, OpenRouter). Enter
  adds it under a free name (`ollama`, `ollama-2`, …).
- **Use for:** a ‹ provider › chooser per function:
  - panel and default: `ai.provider`
  - notification digest: `ai.digest`
  - chat suggestions: `ai.chats`
  - questions from the phone: `ai.phone`

  An empty value means "same as the default" (`AiCfg::for_fn`). The row says whether the text
  stays on the computer (Claude Code, 127.0.0.1/localhost) or goes to the provider.

Every change goes through `config.set`/`config.unset`, so it is journaled and undoable.

`ai.providers.<name>.model` may be empty now ("not chosen yet"). A request to such a provider
fails with "no model chosen for <name>: Setup → AI" instead of the config being refused.

While the hidden key input is open, it takes the keys before any mode (`card::key`), and Setup's
filter ignores the field.

## Tests

The tests ran in the guest against a mock OpenAI-compatible server on 127.0.0.1:8080 (a short
Python script answering `/v1/models` and `/v1/chat/completions` with SSE). They covered:

- adding a provider, with its first model set automatically
- switching models with →
- the test call ("ok in 4 ms: Hello, I am mock-small.")
- chat suggestions through that provider ("suggestion by local")
- removing a provider, after which the functions fall back
- the key input without a Secret Service, which gives a short error

Introspect: `luneo --json introspect | jq .setup.ai` (selected, preset, tests, models, keys).

Not done yet (B-117): forcing a local model for single chats.
