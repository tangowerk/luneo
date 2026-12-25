# Dictation (B-061, M16)

Speech to text into whatever you are working in. A feature since 2026-12-23 (`apps/dictation`, docs/apps.md):
its service `luneo-ear` records, finds the pauses and has a transcription server recognise the parts; luneod
(`dictate.rs`) owns the keys, the display and the typing.

## Use

| Trigger | What happens |
|---|---|
| Hold **Menu** (the key between right Alt and right Ctrl on full keyboards) | Push-to-talk: records while held; no modifier is down, so the text is typed while you speak. |
| Tap **Menu** (shorter than `tap_ms`) | Nothing is recorded ("Hold the key while you speak"): the keys are push-to-talk only since 2026-12-10 (the author: tapped dictations ended on wrong pauses). `tap = true` brings back "until a pause". |
| Hold **Super+<** (laptops without a Menu key; the key left of Y/Z on ISO keyboards) | Push-to-talk: records while `<` is held. Let go of Super and keep only `<` held: the text is typed while you speak. With Super still held it waits and appears on release. |
| Tap **Super+<** | Like Menu: nothing, unless `tap = true`. |
| The **microphone** at the right end of the panel's search field | Dictates until a pause; a second click stops. Filled in the accent colour while it records. Hidden with dictation off and in password fields (Wi-Fi, API key; a key press is refused there too). MCP ref `panel:mic`. Where the text goes (`palette::dictate_into`, also for the keys while the panel is open): an open notification reply gets it appended; an empty search field on the panel becomes an AI request (`< ` in front); a search (a mode such as Music, Emoji, Setup's filter, or a plain search term) gets it without the closing full stop; an AI request or `@session` reply being written gets it as spoken. When the whole dictation is in (`send`, default on): an AI request is sent at once, an `@session` reply too when the name matches exactly one session, a notification reply after a 2 s countdown shown in its field (any key stops it, closing the panel too); searches are never sent (Enter would run their first result). |
| Hold **Ctrl+Menu** or **Super+Ctrl+<** | A spoken **AI command** (2026-12-10, the author): "verschiebe das aktuelle Fenster auf Workspace zwei". Records while Menu / `<` is held (Ctrl and Super may be let go); nothing is typed. When every part is recognised, the text goes to luneo's AI as a new conversation (`ai::ask`, like `< …` in the panel) and the panel stays closed. The OSD shows "Speak your command", the words, then each step as it runs ("move kitty: workspace 1 → 2"), then the answer for 4 s (no answer: the last step). The panel opens on the AI view only when the panel was open already, the AI asks for a confirmation (log out, restart, shut down) or the answer is longer than one OSD line (90 characters); `<` in the panel shows the conversation later. |
| `luneo dictate [start [KEYSYM]\|ai [KEYSYM]\|toggle\|stop\|cancel\|last\|undo]` | The same from a shell or another bind; `start less` is what the bind runs (a held key ends it, so from a shell it stops at once); `ai` records an AI command (without KEYSYM until a pause). Action `dictation.start` with `ai = true`. |

Where the text goes, decided when recording starts:

1. luneo's panel is open: into its input at the cursor (with `<` in front it becomes an AI request,
   Enter sends it).
2. The focused window is a Claude Code session's terminal: typed into that session, **without**
   Enter.
3. Otherwise: typed into the focused window through luneo's virtual keyboard (any Unicode: ä, ß, é).

While you speak, every pause of `segment_ms` (600 ms) inside the speech sends the part so far for
recognition: in tap mode its text is typed at once (about a second after the pause) while you go on
speaking; parts are joined with spaces. luneo types only while no modifier is held (otherwise the
characters would trigger Super binds): with the key held, the parts wait and all appear on release
(the panel's input gets them at once). Whisper sees each part alone, so a pause mid-sentence may
start the next part with a capital or end the previous one with a full stop. A second dictation into the same place within two minutes is joined with a space.
`dictate last` types the last dictation (all its parts) again where the focus is; `dictate undo`
removes it with Backspace if its window still has the focus.

The OSD shows "Recording" with a level bar (accent icon); with `preview` (default on) it shows the
words recognised so far instead, newest at the right (the part being spoken is recognised again
about every second and its words may still change), then "Transcribing…" or the text with "…". Problems show in
the OSD and in `luneo --json introspect | jq .dictation` (`error`, `timing`).

## Settings

Setup → Features, below Dictation (rows of `apps/dictation/app.toml`): language, live words, the pause that sends a part,
sending in the panel, tapping the key, pauses, sensitivity, longest recording, replacements (typed in place, separated by
commas), warm-up, the recognizer's address and model. The line under Dictation says how the last recognition went.
Every change is a journalled `config.set` (`luneo undo`). A `[dictation]` section of before moves to `[app.dictation]` by itself.

## Config

```toml
[app.dictation]
on = true
endpoint = "http://127.0.0.1:52625/v1/audio/transcriptions"   # OpenAI-compatible
model = "whisper-v3:turbo"
warm = true            # send the server a silent clip once it is up (first dictation quick)
language = ""          # two-letter code; empty: luneo's language (ai.language, keyboard layout, locale)
tap = false            # keys are push-to-talk only; true: a tap dictates until a pause
tap_ms = 300           # shorter press = a tap
send = true            # in the panel: send AI requests / @session replies, notification replies after 2 s
silence_ms = 1500      # pause that ends a dictation from the panel's microphone (or a tap)
segment_ms = 600       # pause inside the speech that sends the part so far (0: all at the end)
preview = true         # live words in the OSD while speaking
speech_dbfs = -45      # below this never speech
speech_margin_db = 10  # speech: this much above the noise floor (quietest 100 ms of the last 2.5 s)
min_speech_ms = 250    # less speech than this: dropped, nothing is sent
max_s = 120            # longest recording
replace = "Bild = Build, cloud code = Claude Code"   # whole words, any case (FastFlowLM ignores Whisper's prompt)
```

Why Menu (2026-12-09: one key instead of a combo): a single key leaves no modifier held, so
typing can go on during push-to-talk; Linux desktops barely use it (some apps open a context menu,
also reachable by right click or Shift+F10). The Fn key never reaches the computer. Guest check:
held Menu types each part while held. While any key is held, Hyprland read the first key after
a new keymap of luneo's virtual keyboard with the old one: the first character of each typed part
was lost ("eute", and on the author's real keyboard every joining space: "Test.mit"). The virtual keyboard
now taps Shift after a keymap change (Shift in any keymap); guest: three runs of typing around a
held key and a held-Menu dictation complete.

The bind lives in the generated Hyprland config (`assets/hypr/defaults.toml`); change it in
Setup → Keys. A different held key needs its keysym in the command (`dictate start <keysym>`).

## Recognition server

Default: FastFlowLM on an AMD Ryzen AI NPU, `luneo-stt.service` (user unit, always running:
`flm serve -a whisper-v3:turbo --port 52625`, ~1 GB reserved).

Measured on the author's X13 (2026-12-09, Ryzen AI NPU, flm 1.0.14): server up ~1 s after start; idle
0 context switches and 0 CPU over 30 s; PSS 1.0 GB fresh, 2.4 GB after the first recognition
(Shmem, NPU buffers). Recognition: the first after a start ~1.5–1.9 s, then 0.7–1.2 s for
0.5–15 s of audio (language set; without one auto-detection adds ~0.3 s). `warm` (default on)
sends 0.5 s of silence when the service starts or the recognizer changes, once the server
answers (waits up to 2 min), so the 2.4 GB are held from the login on. A restart of luneo-stt
alone leaves it cold until the next dictation. Setup and checks:
docs/system-requirements.md and `luneo doctor` (group Dictation). The NPU needs unlimited locked
memory, effective after a new login.

Any server with the same API works: a whisper.cpp server (`whisper-server`, Vulkan on the GPU) or a
remote one; only local `http://127.0.0.1` / `localhost` endpoints are checked before recording.
Request: multipart `file` (WAV, 16 kHz mono 16-bit), `model`, `language`, `response_format=json`;
answer `{"text": …}`.

## How it works

Service (`apps/dictation/service`: `main.rs` recordings, parts, previews; `mic.rs` microphone and speech detection;
`speech.rs` recognizer and what is done with its text) and luneod (`dictate.rs`; `dictate/link.rs` the connection).

- The service runs while Dictation is on and luneod keeps one connection to it, so a key press records at once. Idle it
  only waits. It comes back after a crash or an update; what it was doing is lost, and the OSD says so.
- JSON lines on its socket. luneod says `settings {settings}`, `start {rec, hold, language}`, `tapped {rec}` (the held key was
  only tapped: on until a pause), `stop {rec}`, `cancel {rec, all}` (`all`: also drop its parts at the server),
  `transcribe {path, req}` (a voice message; answered by `reply`). It says, only to who started recording `rec`:
  `level {level, db, speech_ms, parts, text}` every 66 ms (`text`: the words so far), `ended {text}`, `part {text, audio_ms,
  server_ms}` for each part to type, and once `done {note, error}` when nothing more comes.
- The microphone is a PipeWire stream on a thread of its own, only while recording; audio stays in memory.
- luneod ends a held recording by the bind's release, and throws it away when that can't come any more (longest recording,
  locked, bind gone).
- Before sending: clips with less than `min_speech_ms` above `speech_dbfs` are dropped (Whisper
  invents text on silence). After: known silence phrases ("Untertitel im Auftrag des ZDF", "Thanks
  for watching" …) and repetition loops are dropped, then the replacements.
- Speech detection: a chunk is speech when it is `speech_margin_db` above the noise floor (the
  quietest 100 ms block of the last 2.5 s) and above `speech_dbfs`. A fixed level failed on the author's
  X13: its digital microphone rests at about -28 dBFS, so every chunk was "speech", no pause was
  ever found and a 17 s dictation went as one part. The journal logs per recording: recorded and
  speech ms, the floor, the parts.
  The level is measured after a 4th-order high-pass at 200 Hz (the audio sent stays as recorded):
  the X13's room noise was -20 dBFS below 150 Hz plus a DC offset of about -30 dBFS, but only -40
  to -45 dBFS between 300 and 3000 Hz. Unfiltered, the floor read -30 dBFS and the author's speech often
  stayed under floor + 10 dB: several spoken dictations counted 0 ms of speech and were dropped.
- Typing while Super is held is not possible: luneo's virtual keyboard would trigger Super binds
  (Hyprland merges modifiers of all keyboards), and Hyprland's send_shortcut (bypasses binds)
  reaches kitty as nothing while Super is down (checked in the guest). Hence "let go of Super,
  keep `<`".
- Parts: once `segment_ms` of quiet follows at least `min_speech_ms` of speech, the part (from the
  previous cut, with 200 ms of the pause in front) goes to the server; the recording goes on.
- Preview: every 900 ms while speaking, and at once when a pause begins (150 ms quiet), the current
  part is recognised again; never while a part waits for its text, one at a time. The preview sent
  at the start of a pause covers the part's speech: when the part is cut that preview stands in
  for it (its text, or its answer when it returns), so the part costs no second request (the NPU
  runs one recognition at a time; a separate request waited for the preview: 2.2 s instead of 0.8).
- Texts are typed in order from one queue (`flush`); while a modifier is held it waits as long as
  the recording runs, afterwards at most 3 s.
- One worker thread (ureq) sends parts and previews in order, one request at a time, started on
  first use: FastFlowLM handles overlapping requests badly (with a separate preview thread a part
  arriving during a preview made both take 9–10 s instead of ~1 s each; seen in the author's test
  2026-12-09). After that the author's runs took 0.76–1.0 s for 1.3–4.1 s of audio.
- Speed (2026-12-10, test speech, 3 runs each): ~0.75 s fixed per request (Whisper's 30 s window)
  plus ~0.06 s per second of audio (1.5 s → 0.8–1.0, 6 s → 1.1, 11.8 s → 1.5). `flm --pmode turbo`
  gains only 1–3 % (not used). A part appears ~1–1.2 s after a pause. The author kept `segment_ms` = 600
  (400 would be 0.2 s quicker with more mid-sentence cuts). Re-measure with flm 1.0.15 (Arch still
  ships 1.0.14).
- The journal logs each delivery ("N characters to DEST while recording") and waits for the
  modifier keys ("text waits until the modifier keys are released", "released after N ms").

## Tests

- `cargo test --release -p luneo-ear` (parts, previews, filters, WAV, speech counting), `-p luneod dictate` (keys, order, typing).
- Guest, without a microphone: `GUEST_ENV="LUNEO_DICTATE_FILE=/path/speech.wav LUNEO_GUEST_ALLOW=dictation." scripts/wm-guest.sh start`
  feeds the WAV (16 kHz mono 16-bit) in real time while recording (silence after its end); point `[app.dictation] endpoint` of
  the guest config at a mock server (answers `{"text": …}`, log the form fields), open a kitty probe
  (`stty -icanon -echo; cat > file`) and run `scripts/wm-guest.sh run luneo dictate` / `stop`.
  Checked 2026-12-09: typed text with umlauts and ß, joining space, panel input + undo, silence
  dropped without a request, server down → OSD error, tap → until-pause mode.
  Parts/preview (2026-12-09, real flm, espeak-ng speech with two 0.9 s pauses, 11.8 s): tap mode
  types part 1 at 5.2 s while part 2 is spoken, each part 0.7–0.9 s after its cut; held
  Super+< (guest MCP `keyboard press super+less hold_ms 14000`; wtype's held keys are invisible
  to `hl.is_key_down`) keeps all three parts waiting and types them on release; preview off:
  ~1 s per part. Same speech over pink noise at -28 dBFS (the author's mic): three parts (the fixed
  threshold found none). `keyboard down "super less"`, `up "super"`, 13 s later `up "less"`: each
  sentence typed while `<` is still held. A panel left open in the guest takes the text (dest panel): close it first.
- AI command (2026-12-10, guest, real flm, espeak-ng speech, mock Anthropic provider answering
  with a `window_move` tool call): `luneo dictate ai` and a held Ctrl+Menu through guest MCP
  `keyboard down "ctrl Menu"`, `up "ctrl"`, 5.5 s later `up "Menu"` (recording 6.2 s, ended on the
  release): the probe window moved from workspace 1 to 2, panel closed, OSD steps as above.
  Not checked: an answer long enough to open the panel.
- Real microphone and the NPU: needs the user (voice, re-login for memlock).
