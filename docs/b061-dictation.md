# Dictation (B-061, M16)

Speech to text into whatever you are working in. luneo records and routes; a transcription server
does the recognition. Decisions: SPEC 2026-12-09.

## Use

| Trigger | What happens |
|---|---|
| Hold **Super+<** (the key left of Y/Z on ISO keyboards) | Push-to-talk: records while held, transcribes on release. Releasing Super first is fine. |
| Tap **Super+<** (shorter than `tap_ms`) | Records until a pause (`silence_ms` after speech was heard); another press stops it. |
| `luneo dictate [start [KEYSYM]\|toggle\|stop\|cancel\|last\|undo]` | The same from a shell or another bind; `start less` watches the `<` key like the bind. |

Where the text goes, decided when recording starts:

1. luneo's panel is open: into its input at the cursor (with `<` in front it becomes an AI request,
   Enter sends it).
2. The focused window is a Claude Code session's terminal: typed into that session, **without**
   Enter.
3. Otherwise: typed into the focused window through luneo's virtual keyboard (any Unicode: ä, ß, é).

luneo types only after every modifier is released (otherwise the characters would trigger Super
binds). A second dictation into the same place within two minutes is joined with a space.
`dictate last` types the last text again where the focus is; `dictate undo` removes it with
Backspace if its window still has the focus.

The OSD shows "Recording" with a level bar (accent icon), then "Transcribing…". Problems show in
the OSD and in `luneo --json introspect | jq .dictation` (`error`, `timing`).

## Config

```toml
[dictation]
enabled = true
endpoint = "http://127.0.0.1:52625/v1/audio/transcriptions"   # OpenAI-compatible
model = "whisper-v3:turbo"
warm = true            # send the server a silent clip once it is up (first dictation quick)
language = ""          # two-letter code; empty: luneo's language (ai.language, keyboard layout, locale)
tap_ms = 300           # shorter press = dictate until a pause
silence_ms = 1000      # pause that ends a tapped dictation
speech_dbfs = -45.0    # level that counts as speech
min_speech_ms = 250    # less speech than this: dropped, nothing is sent
max_s = 120            # longest recording

[dictation.replace]    # whole words, any case (FastFlowLM ignores Whisper's prompt)
"Bild" = "Build"
```

The bind lives in the generated Hyprland config (`assets/hypr/defaults.toml`); change it in
Setup → Keys. A different held key needs its keysym in the command (`dictate start <keysym>`).

## Recognition server

Default: FastFlowLM on an AMD Ryzen AI NPU, `luneo-stt.service` (user unit, always running:
`flm serve -a whisper-v3:turbo --port 52625`, ~1 GB reserved).

Measured on KC's X13 (2026-12-09, Ryzen AI NPU, flm 1.0.14): server up ~1 s after start; idle
0 context switches and 0 CPU over 30 s; PSS 1.0 GB fresh, 2.4 GB after the first recognition
(Shmem, NPU buffers). Recognition: the first after a start ~1.5–1.9 s, then 0.7–1.2 s for
0.5–15 s of audio (language set; without one auto-detection adds ~0.3 s). `warm` (default on)
sends 0.5 s of silence when luneod starts or the dictation settings change, once the server
answers (waits up to 2 min), so the 2.4 GB are held from the login on. A restart of luneo-stt
alone leaves it cold until the next dictation (or a luneod restart). Setup and checks:
docs/system-requirements.md and `luneo doctor` (group Dictation). The NPU needs unlimited locked
memory, effective after a new login.

Any server with the same API works: a whisper.cpp server (`whisper-server`, Vulkan on the GPU) or a
remote one; only local `http://127.0.0.1` / `localhost` endpoints are checked before recording.
Request: multipart `file` (WAV, 16 kHz mono 16-bit), `model`, `language`, `response_format=json`;
answer `{"text": …}`.

## How it works (`crates/luneod/src/dictate.rs`)

- A PipeWire capture stream on luneod's own PipeWire connection (no thread, no RT callback), only
  while recording; audio stays in memory. Idle cost: none.
- Every 66 ms while recording: level for the OSD (redrawn only on visible changes), push-to-talk
  key check (`hl.is_key_down` through Hyprland's `eval`, which errors on purpose while the key is
  down), pause detection, `max_s`.
- Before sending: clips with less than `min_speech_ms` above `speech_dbfs` are dropped (Whisper
  invents text on silence). After: known silence phrases ("Untertitel im Auftrag des ZDF", "Thanks
  for watching" …) and repetition loops are dropped, then `[dictation.replace]`.
- One worker thread (ureq) for requests, started on the first dictation.

## Tests

- `cargo test -p luneod dictate` (filters, WAV, multipart, speech counting, language codes).
- Guest, without a microphone: `GUEST_ENV="LUNEO_DICTATE_FILE=/path/speech.wav" scripts/guest.sh start`
  feeds the WAV (16 kHz mono 16-bit) at stop instead of recording; point `[dictation] endpoint` of
  the guest config at a mock server (answers `{"text": …}`, log the form fields), open a kitty probe
  (`stty -icanon -echo; cat > file`) and run `scripts/guest.sh run luneo dictate start` / `stop`.
  Checked 2026-12-09: typed text with umlauts and ß, joining space, panel input + undo, silence
  dropped without a request, server down → OSD error, tap → until-pause mode.
- Real microphone and the NPU: needs the user (voice, re-login for memlock).
