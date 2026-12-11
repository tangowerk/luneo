# B-116 WhatsApp – spike (2026-12-11)

Spike `spike/wa` (whatsapp-rust 0.8, MIT): links as a device, loads history, counts events
(prints counts only, never text, names or numbers). Store `$XDG_STATE_HOME/luneo/whatsapp-spike/wa.db`
(dir 0700), QR as PNG next to it. SIGUSR1 prints stats, SIGUSR2 sends a test text to the account's
own chat only, SIGTERM stops.

## Results (KC's account, X13)
- Linking: the first try asked for the full-sync device row (`PlatformType::UWP`,
  `require_full_sync`, `full_sync_days_limit`) with os "luneo" and without `on_demand_ready`:
  the phone said "couldn't link device, try again later" and the client saw no event at all.
  The browser row (`PlatformType::Chrome`, os "luneo") linked at once; the phone lists it as
  "Google Chrome (luneo)".
- History (recent sync, browser row): 3 s after pairing 42 chats / 712 messages (326 KB
  decompressed) in 5 chunks (status, push names, bootstrap, non-blocking, recent 100 %).
  Older messages need on-demand history requests (not tried yet).
- Restart reuses the session: connected 0.6 s after start, no QR.
- Self-chat send: server ack after 219 ms.
- Cost while connected and idle: Pss 18.0 MB (Pss_Anon 4.8 MB, the rest is the 18 MB binary),
  5 threads, 0.53 wakeups/s (keepalive), CPU 0.000 %. Store 1.9 MB.

## Pitfalls
- The library's default `PresencePolicy::Automatic` announces the account online on every
  connect: contacts see it online and the phone stops notifying. luneo must use `Manual`
  (set before the first connect) and only send `available` while the user reads a chat.
- Don't retry a failed link in quick succession: WhatsApp rate-limits linking.

# M17a – chats in the panel (2026-12-11)

## Pieces
- `crates/wa` → `luneo-wa`: the only process that talks to WhatsApp (whatsapp-rust 0.8, Chrome
  device row, `PresencePolicy::Manual`). JSON lines: commands on stdin (`link`, `unlink`,
  `status`, `chats`, `open {chat,limit,before}`, `send`, `read {chat,receipts}`, `media`, `thumb`,
  `quit`), events on stdout (`status`, `qr`, `history`, `chats_changed`, `chat`, `msg`,
  `changed`, `receipt`, `reply`). Store in `$XDG_STATE_HOME/luneo/whatsapp` (dir 0700, umask
  077): `session.db` (keys, whatsapp-rust's SQLite store) and `chats.db` (chats, messages, names,
  LID↔phone aliases). Without `session.db` it never touches the network until `link`.
  `LUNEO_WA_SELF_ONLY=1` refuses sends outside the own chat (`scripts/wa-selftest.py`).
- `--demo` / `--demo-unlinked`: invented chats in memory, no network; `link` shows a fake code
  and "pairs" after 8 s; sends are echoed and answered after 2 s. A guest luneod always runs the
  demo (`LUNEO_WA_DEMO_UNLINKED=1` in GUEST_ENV for the unlinked start).
- luneod `whatsapp.rs`: runs luneo-wa while `[whatsapp] enabled` (default off), restarts it with
  backoff (4 crashes in 60 s → `failed`), keeps the chat list, the open chat and toasts.
  Introspect `.whatsapp` (counts only).
- Setup → WhatsApp (`setup_whatsapp.rs`): unlinked it explains the risk (unofficial client,
  own account only, data stays local) and asks twice; then the QR code (qrcode crate, painted as
  rects) until the phone pairs. Linked: notifications, read receipts, unlink (asks twice: logs the
  device out, deletes the store, turns `enabled` off).
- Panel mode `chats` (`chats.rs`, mockup variant A): list left, chat right. ↑↓ browse (no read
  receipts), → / Enter / click into the chat (marks it read), typing goes to the input, Enter
  sends, Shift+Enter new line, PgUp older (loads more), ←/Esc back. Typing in the list filters
  (archived chats only when searched). Dictation goes into the input while the chat has focus.
- Toasts: one per message (tag `whatsapp:<chat>`, muted/archived chats quiet, not while that chat
  is open), Reply sends to the chat, "Mark read", body click opens the chat. Opening or reading a
  chat closes its toasts.
- Action `whatsapp.status` (MCP `panel:whatsapp`): state and counts only. Agents get no access to
  chat contents in M17a; that is a decision for M17b (smart answers) with its own consent.

## Reply suggestion (KC 2026-12-11)
- In a chat, Tab or the "✦ suggest" chip asks the configured AI provider (`crate::ai::oneshot`, no tools)
  for the user's next message: the chat's last 40 messages (oldest first, "me" for the user, media as
  their preview line), the chat name, one-to-one or group, the current time. The answer goes into the
  input, marked "suggestion by <provider> · nothing is sent until you press enter"; Enter sends it like
  any text.
- A draft the user typed is the intent ("turn it into the message they want to send"); Tab on an
  unchanged suggestion asks for a different one. Typing, Enter, Backspace or ← while it is written
  drop the pending suggestion (the user's input wins); Esc stops it.
- `[whatsapp] suggest` (default on, Setup → WhatsApp "Reply suggestions": names the provider the text
  goes to). Without a provider the chip is hidden.
- Guest test: a mock Anthropic Messages server (SSE) as `[ai.providers.mock]` (`type = "anthropic"`,
  `key = false`) in the guest's cfg/luneo.toml; the mock logs the request, so the prompt can be checked.

## Sending voice messages (2026-12-11)
- In an open chat Ctrl+R or the 🎤 chip right of the input records from the microphone
  (`voicenote.rs`, its own PipeWire capture stream `luneo-voice-message`, 16 kHz mono in memory,
  shared code with dictation: `dictate::capture`). The input shows a blinking dot, the time, a
  level bar; the chip turns into "send ➤". Enter, Ctrl+R or the chip send it, Esc drops it.
- Never sent without the user's key or click: leaving the chat (Esc out, another chat, panel
  closed) drops the recording. Under 0.7 s it is dropped as a slip ("too short, not sent").
  At 15 minutes recording stops and the clip waits for Enter / Esc. Dictation refuses to start
  while a voice message records, and the other way round.
- The clip goes as WAV to `~/.cache/luneo/voice/` (clips older than a day are removed on the next
  recording); luneo-wa `send_file` with `voice: true` encodes it with ffmpeg (Opus in Ogg, mono
  48 kHz, 32 kb/s, `-application voip`), computes the 64-value waveform and sends an
  AudioMessage with `ptt` (the recipient sees a voice note with its waveform).
- Introspect `.whatsapp.voice` (`recording`, `ms`, `level`, `full`, last `error`). Guest test:
  `GUEST_ENV="LUNEO_DICTATE_FILE=<16 kHz mono wav>"` stands in for the microphone (the clip is
  the file up to the recording's length); the demo phone stores and even transcribes it.

## Voice messages as text
- `[whatsapp] transcribe` (default on, Setup row "Voice messages as text"): a voice message that
  arrives, or shows in the open chat (newest 8), is downloaded by luneo-wa (`media`), converted by
  ffmpeg to 16 kHz mono WAV and sent through the dictation queue (`dictate::transcribe_file`, one
  request at a time with dictation; language detected by the server). The text goes back to
  luneo-wa (`transcript {chat,id,text}`, column `msgs.transcript`, event `msg_changed`), the
  downloaded file is deleted. Failures are not retried in the same session.
- The bubble shows "🎤 0:08" and the text below; the list preview and the reply suggestion use it.
- Demo: luneo-wa `--demo` speaks a sentence with espeak-ng for voice messages, so the whole path
  runs in the guest against the real dictation service.

## Chats in the search
- Every named chat is an entry in the full search (group "Chats", key `chat:<id>`, searched by name
  only, not by message text); Enter runs `whatsapp.open` (opens the Chats mode on that chat and marks
  it read). `whatsapp.open` is not in any MCP group: agents can't open chats.

## Media viewer (2026-12-11)
- KC: no outside viewers. Clicking a media bubble (or Ctrl+O: the newest media on screen) opens
  `chatview.rs` over the whole chats area: images and stickers fitted (images loader, `Fit::Contain`),
  videos and audio played by ffmpeg (`-re`, frames as raw RGBA at exactly the drawn physical size on
  a pipe → `put_image` under one key; sound via `-f pulse`; ffprobe first for size, duration, audio).
  Space pauses (SIGSTOP/SIGCONT), Shift+←/→ and clicks on the track seek (restart with `-ss`), ←/→
  step through the chat's media, Esc/backdrop closes. Documents still open outside. Closing the panel
  or leaving the mode stops playback. introspect `.whatsapp.viewer`.
- Demo: luneo-wa `--demo` makes an ffmpeg test pattern for images and a silent 6 s test video. Guest
  sound goes to the user's real PipeWire (the espeak voice message is audible).

## Chat input
- A real cursor (arrows, Ctrl+arrows, Home/End, Delete, BackSpace, insert/paste/dictation at the
  cursor); the input wraps and grows to six lines, Up/Down move between them.

## History sync settings (2026-12-11)
- After KC's first link the store held only ~20 messages per active chat, no image thumbnails, and the
  phone never answered on-demand requests. The browser row of DeviceProps leaves the runtime fields of
  `HistorySyncConfig` unset; luneo-wa now sets `on_demand_ready`, `complete_on_demand_ready`,
  `recent_sync_days_limit = 90`, `thumbnail_sync_days_limit = 90`. DeviceProps travel with the pairing:
  takes effect only after unlinking and linking again. luneo-wa logs history chunks (type and counts
  only) and on-demand requests to luneod's journal.

## Images without a thumbnail
- Images from the history sync carry no `jpegThumbnail` (checked on KC's store: none of 23 had field 16,
  none a `thumbnailDirectPath`). luneod downloads such images of the open chat (newest 12, at most 6 at
  once, through luneo-wa's `media`) and shows the file scaled in the bubble; failures aren't retried in
  the session. Live images with a thumbnail keep using it. introspect `.whatsapp.previews`.

## Older messages from the phone
- Scrolling to the top of a chat reads older messages from the store first; when it has none left,
  luneod asks the phone once per scroll to the top (`history {chat}` → whatsapp-rust
  `fetch_message_history`, anchor = the oldest stored message, 50 messages). The phone answers with an
  ON_DEMAND history chunk; luneo-wa stores it without touching unread counts or flags and emits
  `older {chat,count}`; luneod reloads. No answer within 30 s or count 0: "no older messages from your
  phone" (the phone must be online). Chats without any stored message have no anchor and can't ask.
- The view stops scrolling once the oldest message is on screen (`max_scroll` from the last paint).
- Demo: the "phone" answers once per chat with 30 invented messages, then with none.

## Scrolling, copy and paste, drag and drop (2026-12-11)

- **Scrolling** is in pixels: the wheel (also fine wheels and touchpads) moves the messages
  4 px per wheel unit, arrows 48 px, PgUp/PgDn 85 % of the area; the view eases towards the
  target in 16 ms steps (one paint per step). The message area is clipped
  (`Canvas::clip`, a Vulkan scissor per instance range), so half-scrolled messages end at the
  header and the input; their hit rects are clipped the same way.
- **Copy:** a click on a message picks it, Shift+click or Shift+↑↓ extend the pick, Ctrl+C
  copies: one message as its text, one downloaded image as the image itself (other media as
  the file, `text/uri-list`), several as `Name: text` lines. Without a pick Ctrl+C copies the
  draft. Esc drops the pick.
- **Selecting text in the input:** Shift+←→ (Ctrl: by word), Shift+Home/End, Shift+↑↓ (only with
  a draft; an empty input keeps Shift+↑↓ for picking messages), Ctrl+A; with the mouse: drag,
  Shift+click extends, double click picks a word, triple click everything. Ctrl+C / Ctrl+Insert
  copy the selection, Ctrl+X / Shift+Delete cut it, Ctrl+V / Shift+Insert, typing, BackSpace and
  Delete replace it; ← → without Shift end it at its side, Esc drops it. Introspect
  `.whatsapp.input.selected` counts the selected characters.
- **Paste:** Ctrl+V takes, in this order, files copied in a file manager (`text/uri-list`), an
  image (written to `~/.cache/luneo/pasted/`), or text. Files and images become attachments:
  chips above the input (× or BackSpace at the start of the input remove them). Enter sends
  each file, the draft as the first one's caption.
- **Drag and drop:** luneod binds the seat's `wl_data_device` (dnd.rs; the clipboard stays on
  ext-data-control). Files dropped on an open chat become attachments, dropped text goes into
  the draft; the chat shows "Drop to send to …" while a drag is over it. A media message whose
  file luneo has (downloaded images) can be dragged out: `text/uri-list` plus the image type.
  A plain click on media still opens the viewer (on release, not on press).
- **Sending files** (luneo-wa `send_file {chat, path, caption}`, outgoing.rs): images go out as
  JPEG (others converted with ffmpeg, transparency onto white) with a ~100 px thumbnail and
  their size; MP4 as video (thumbnail, length); audio files as audio; everything else as a
  document with its name. Limit 100 MB (encrypted in memory). The sent file is cached under
  `media/` and the message's proto is stored, so it shows at once and downloads again later.
- Introspect: `.whatsapp.dnd {device, over, dragging_out}`, `.attachments`, `.picked`.
- Drops also land on a row of the chat list: that chat opens with the files attached (the row
  is outlined while the drag is over it; the offer is accepted per position).
- A press on a media message starts its download (also used by the viewer on release, no
  second download); a drag that starts before the file is there begins when it arrives, as long
  as the button is held. Files luneo has (viewed, sent, dragged) are kept per message id
  (`whatsapp::local_file`) for copies and drags.

## Control from the phone (M17c, B-118, 2026-12-11)

Setup → WhatsApp → "Control from your phone" (`[whatsapp] control`, default off;
`control_word`, default `luneo`). A message the account writes into its own chat
("Message yourself") whose first word is the control word runs a command; luneo answers in
the same chat, prefixed `luneo:` (so its answers never trigger again). chatctl.rs.

- Only the own chat, only messages written by the account (`mine`), only text, only messages
  younger than 2 minutes (history and resyncs never run), each message id once.
- At most 6 commands a minute; beyond that one "too many commands" answer, then silence.
- Commands: `help`, `status` (lock state, battery, volume, what plays, unread chats, DND),
  `lock`, `volume 30|+10|-10` (no number: the level), `mute`, `unmute`, `play`/`pause`,
  `next`, `previous`, `dnd on|off`, `notify <text>` (a toast "From your phone"),
  `screenshot` (the focused monitor as an image into the own chat; refused while locked),
  `ask <question>` (the configured AI provider answers in the chat). Some German words work
  too (hilfe, sperren, lautstärke, weiter, zurück, zeig, frag, bildschirm).
- Refused on purpose: shutdown, reboot, logout, suspend, hibernate, sending to others, unlink
  (irreversible or reaching other people stay at the desk). Actions run through
  `actions::run` with journal, so `luneo undo` reverts a volume change.
- Introspect `.whatsapp.control {on, word, log[{at, cmd, outcome}]}` (last 20; the journal
  logs the command word and outcome, never the message text).
- Guest test: the demo luneo-wa reads `phone-in` in its store dir
  (`$XDG_RUNTIME_DIR/luneo-guest/state/luneo/whatsapp/phone-in`) every 300 ms; each line
  arrives as a message the account wrote on its phone (own chat, or `chat<TAB>text`). Don't test
  volume/mute/media there: the guest's audio is the host's PipeWire and internal actions are not
  guest-blocked.

## Encryption at rest (deferred, 2026-12-11)
- Checked: the disk has no LUKS and the system runs no Secret Service (gnome-keyring is not installed
  since the 2026-12-04 reinstall). A key file next to the store would protect nothing.
- Works technically: `libsqlite3-sys` feature `bundled-sqlcipher` (unifies with whatsapp-rust's store),
  `SqliteDatabaseConfig.connection_init` keys the session store's connections (`PRAGMA key` first),
  `sqlcipher_export` converts a plain store in place (prototype tested, then removed).
- KC deferred it. Decided for later: without an unlocked keyring WhatsApp keeps running unencrypted and
  Setup warns visibly; once a keyring exists the store is converted automatically. Needs gnome-keyring
  plus `pam_gnome_keyring` in greetd's PAM (system-requirements), also useful for B-120's API keys.

## Tests
- Guest: `GUEST_ENV="LUNEO_WA_DEMO_UNLINKED=1" scripts/guest.sh start`, then `luneo panel show
  setup`, `panel.type 'keys="whatsapp<enter><down><enter><enter>"'`, `luneo wait 'whatsapp.qr > 0'`,
  `luneo wait 'whatsapp.status == connected'`. Chats: `luneo panel show chats`,
  `panel.type 'keys="<down><enter>text<enter>"'`. Toast reply: `luneo --yes run notify.reply id=nN
  'text="…"'`. Snapshots `card-chats-*`, `card-setup-whatsapp{,-armed}-*`.
- Real account: only `scripts/wa-selftest.py` (own chat, counts only), run by KC.

## Open
- Encryption at rest: whatsapp-rust's SqliteStore has no key hook; files are 0600 in a 0700 dir.
- On-demand history for chats older than the initial sync.
- Group sender names come from push names/address book; LID-only senders may show a number.

## Reply drafts with confirmation (M17b, B-117)

KC's decisions (2026-12-11):
- The AI may draft a reply on its own, but a message only goes out after the user's click.
- What the AI wrote is marked only with 🤖.
- The model is chosen once for all chats: `[ai] chats`, Setup → AI.

How it works:
- **Settings:** `[whatsapp] drafts` (default off) and `mark_ai` (default on), both in Setup → WhatsApp.
- **Draft in the toast:** a new message in a one-to-one chat (not groups, not the own chat) asks
  the chats provider for a reply.
  - It uses the same prompt as Tab in the panel and the last 30 messages of that chat, fetched
    from luneo-wa with `open`. The open chat in the panel is not touched.
  - At most one request per chat at a time, and at most one per 20 s.
  - A voice message waits for its transcript.
- **Confirmation:** the draft replaces the toast with the same tag. The body shows
  "🤖 <draft>", with the actions "🤖 Send", "Mark read" and Reply. "🤖 Send" is the confirmation.
- **The chat's input:** it gets the draft too, unless the user started a message there. It is
  labelled "✦ suggestion by <provider>".
- **When the draft is dropped:** a newer message from the contact, or the user's own answer from
  anywhere, makes it stale.
- **The 🤖 mark:** `whatsapp::send_reply` prefixes "🤖 " when the text is an AI draft or panel
  suggestion sent unchanged. Edited text goes out as the user's own.
- **Introspect:** `.whatsapp.drafts {on, waiting, asking}`. The journal logs "reply draft ready
  (N chars)", never the text.
- **Demo:** the demo "phone" takes `in<TAB>chat<TAB>text` lines in `phone-in`, which arrive from
  the contact.

Guest-tested with a mock OpenAI-compatible provider:
- toast with draft, then "🤖 Send" sends "🤖 …";
- draft in the input, edited, goes out without 🤖;
- sent unchanged from the panel, it goes out with 🤖.
