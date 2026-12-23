# B-116 WhatsApp – spike (2026-12-11)

Spike `spike/wa` (whatsapp-rust 0.8, MIT): links as a device, loads history, counts events
(prints counts only, never text, names or numbers). Store `$XDG_STATE_HOME/luneo/whatsapp-spike/wa.db`
(dir 0700), QR as PNG next to it. SIGUSR1 prints stats, SIGUSR2 sends a test text to the account's
own chat only, SIGTERM stops.

## Results (the author's account, X13)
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

# Since 2026-12-23: an optional app (docs/apps.md)

This replaces what the sections below say about the panel mode `chats`, voicenote.rs, luneod's `whatsapp.rs`, `chats.rs`,
`chatctl.rs` and `setup_whatsapp.rs`, luneod running luneo-wa as its child and media in the panel; the WhatsApp facts
below stay valid.

- `apps/chats/service` → `luneo-wa`: while the app is on (`[app.chats] on`, off by default) luneod runs it as the
  transient user unit `luneo-wa`; it stays connected while luneod restarts. In a guest it always shows the demo.
- Clients of `$XDG_RUNTIME_DIR/luneo-wa.sock`: luneod and `luneo-chats`, told apart and checked by `/proc/PID/exe` (same
  directory as luneo-wa, no `LD_*` injection), and the desk inside luneo-wa. JSON lines; `link` and `unlink` only from
  the window, `settings` only from luneod. `viewing` (chat on screen: no toast), `show {chat|account}` (kept until a
  window connects), `draft`, `search`, `around`.
- The desk (`desk.rs`, a thread and one more client of the hub) does what luneod did before: toasts with quick reply,
  reply drafts and suggestions, transcripts, the chats' names for the search (`app.publish`: memory only, the stores
  are encrypted) and the phone's commands (`control.rs`). It uses luneod's socket; without luneod all that is off and
  the rest works.
- `apps/chats/window` → `luneo-chats`: the window; it ends when closed. Linking, the code, the state of the stored chats
  and unlinking are its account view (`account.rs`: Ctrl+, or Setup → Apps → Chats → Account).

# M17a – chats in the panel (2026-12-11)

## Pieces
- `crates/wa` → `luneo-wa`: the only process that talks to WhatsApp (whatsapp-rust 0.9, Chrome
  device row, `PresencePolicy::Manual`). JSON lines: commands on stdin (`link`, `unlink`,
  `status`, `chats`, `open {chat,limit,before}`, `send`, `read {chat,receipts}`, `media`, `thumb`,
  `quit`), events on stdout (`status`, `qr`, `history`, `chats_changed`, `chat`, `msg`,
  `changed`, `receipt`, `reply`). Store in `$XDG_STATE_HOME/luneo/whatsapp` (dir 0700, umask
  077): `session.db` (keys, whatsapp-rust's SQLite store) and `chats.db` (chats, messages, names,
  LID↔phone aliases). Without `session.db` it never touches the network until `link`.
  `LUNEO_WA_SELF_ONLY=1` refuses sends outside the own chat (`scripts/wa-selftest.py`, `--stdio`).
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

## Reply suggestion (2026-12-11)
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
- The author: no outside viewers. Clicking a media bubble (or Ctrl+O: the newest media on screen) opens
  `chatview.rs` over the whole chats area: images and stickers fitted (images loader, `Fit::Contain`),
  videos and audio played by ffmpeg (`-re`, frames as raw RGBA at exactly the drawn physical size on
  a pipe → `put_image` under one key; sound via `-f pulse`; ffprobe first for size, duration, audio).
  Space pauses (SIGSTOP/SIGCONT), Shift+←/→ and clicks on the track seek (restart with `-ss`), ←/→
  step through the chat's media (documents are skipped: they open only when asked for), Esc/backdrop closes. Closing the panel or leaving the mode stops
  playback. introspect `.whatsapp.viewer` (`doc`: pages/total/page, lines/top, or `outside`).
- Documents (2026-12-13): PDFs show inline as pages (poppler's `pdfinfo` + `pdftoppm -png -scale-to
  1600`, the first 40 pages, into `$XDG_RUNTIME_DIR/luneo-docview-<pid>/<render>`: a folder per
  render, removed when the viewer closes or moves on, and when a render finishes for a viewer that
  is gone; ↑/↓ PgUp/PgDn Home/End turn pages). Text files (`.txt` from a `text/*` mime, or by name:
  md csv log json xml yaml ini toml; up to 512 KB, UTF-8, lines cut after 4000 characters) show as a
  scrolling sheet; each line is wrapped once per width, a first line taller than the sheet is
  clipped. Space does nothing on a document without pages or text.
  Everything else (docx, zip …) shows its name and "no preview"; Enter hands it to another app
  (xdg-open), never on its own. Demo: the Hausverwaltung chat has a 2-page PDF (made by luneo-wa
  itself), a text file and a .docx.
- Demo: luneo-wa `--demo` makes an ffmpeg test pattern for images and a silent 6 s test video. Guest
  sound goes to the user's real PipeWire (the espeak voice message is audible).

## Chat input
- A real cursor (arrows, Ctrl+arrows, Home/End, Delete, BackSpace, insert/paste/dictation at the
  cursor); the input wraps and grows to six lines, Up/Down move between them.

## History sync settings (2026-12-11)
- After the author's first link the store held only ~20 messages per active chat, no image thumbnails, and the
  phone never answered on-demand requests. The browser row of DeviceProps leaves the runtime fields of
  `HistorySyncConfig` unset; luneo-wa now sets `on_demand_ready`, `complete_on_demand_ready`,
  `recent_sync_days_limit = 90`, `thumbnail_sync_days_limit = 90`. DeviceProps travel with the pairing:
  takes effect only after unlinking and linking again. luneo-wa logs history chunks (type and counts
  only) and on-demand requests to luneod's journal.

## Images without a thumbnail
- Images from the history sync carry no `jpegThumbnail` (checked on the author's store: none of 23 had field 16,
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
- **Copy:** a click on a message picks it, Shift+click or Alt+↑↓ extend the pick (Alt+↑↓ also starts one), Ctrl+C
  copies: one message as its text, one downloaded image as the image itself (other media as
  the file, `text/uri-list`), several as `Name: text` lines. Without a pick Ctrl+C copies the
  draft. Esc drops the pick.
- **Selecting text in messages** (C-03, 2026-12-13, `chatsel.rs`): drag inside a message selects
  part of it; the drag can run across messages (in reading order) and scrolls the view while the
  pointer is held past the top or bottom edge of the message area (speed grows with the distance,
  3–40 px per frame). Double click selects a word, triple click the whole message, Ctrl+A after a
  press on a message every loaded message. The selection is drawn behind the text in the bubbles
  and kept by (message id, byte offset of the bubble's text), so it survives scrolling and older
  messages loading. Ctrl+C copies exactly the selected text; across messages as `Name: text`
  lines (each part trimmed). Esc drops it. **Click vs drag:** a press on a message waits; moving
  more than 4 px with the button held starts the text selection at the press point, letting go
  before is a click, which picks the whole message as before (on release now, not on press).
  Shift+press extends a text selection when there is one, else the pick. A text selection and a
  pick exclude each other. Ctrl+C takes the selection where the focus is (messages after a press
  there, the input after a press into it or typing), then the other one, then pick or draft.
  Introspect `.whatsapp.text_selection {messages, chars, focus, dragging}` (counts only).
- **Selecting text in the input:** Shift+←→ (Ctrl: by word), Shift+Home/End, Shift+↑↓,
  Ctrl+A (messages are picked with Alt+↑↓, 2026-12-11); with the mouse: drag,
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
- **Sending files** (luneo-wa `send_file {chat, path, caption}`, outgoing.rs): images (type
  sniffed from the content, else the extension: PNG, JPEG, WebP, BMP, GIF stills) go out as JPEG
  photos (others converted with ffmpeg, transparency onto white; longest side at most 4096 px,
  JPEGs over 16 MB encoded again) with a thumbnail fitted into 100 px and their size; animated
  GIFs as a silent H.264 MP4 with gif playback; MP4 as video (thumbnail, length); audio files as
  audio; everything else as a document with its name. A file whose content is a known image type
  but doesn't decode is refused ("the image could not be read"), not sent as a broken document.
  Limit 100 MB (encrypted in memory). The demo logs `send_file kind= mime= WxH bytes= thumb=`
  (no content) to luneod's journal.
- **Pasted screenshots arrived as `.png` documents (fixed 2026-12-13):** the paste read luneod's
  own selection through a pipe made with `pipe2(O_NONBLOCK)`, which marks both ends; luneod's
  sender then stopped at EAGAIN when the 64 KiB pipe buffer was full, the PNG was cut at 65536
  bytes, ffmpeg couldn't convert it and it fell back to a document. Only the read end is
  non-blocking now, and luneod's senders make the fd they get blocking. The sent file is cached under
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

## Encryption at rest (built 2026-12-13, decided 2026-12-11)
- Both stores are SQLCipher databases (`libsqlite3-sys` feature `bundled-sqlcipher`, one copy for
  rusqlite and whatsapp-rust's diesel store; links the system libcrypto luneo-wa used already, no new
  package). `chats.db` gets `PRAGMA key` right after opening; `session.db` through
  `SqliteDatabaseConfig::with_connection_init` (every pooled connection, before the store's pragmas).
  Raw 256-bit key (`x'…'`), no KDF, so pooled connections open fast. crates/wa/src/crypt.rs.
- The key: 32 random bytes (getrandom) as hex, made by luneo-wa the first time it starts with an
  unlocked Secret Service, stored there as "luneo: WhatsApp store" (`service=luneo whatsapp=store-key`).
  luneo-wa reads it itself (blocking D-Bus before the store opens); it never appears in a log or error.
- A new key is made only while no encrypted store exists (`crypt::has_encrypted`): after a keyring
  reset the old store's key must not be replaced.
- Start (`open_stores`), per store: missing → created keyed when there is a key; opens with the key →
  keyed; opens plain and there is a key → converted; opens plain without a key → stays plain; opens
  neither way → "locked" (an encrypted store whose key is unavailable).
- Conversion (`crypt::convert`): WAL checkpoint (TRUNCATE), row counts per table, `ATTACH … KEY` a
  temporary `<store>.enc-tmp`, `sqlcipher_export`, `user_version` copied; the copy is verified (opens
  with the key, same row counts, does not open plain), fsynced, then renamed over the plain file (the
  directory fsynced). A crash before the rename leaves the plain store and a leftover temp file, which
  the next start removes before converting again; after the rename the store is encrypted. Tested with
  kill -9 in the middle (`LUNEO_WA_TEST_CONVERT_PAUSE_MS` pauses before the verify).
- Without an unlocked keyring WhatsApp runs plain; Setup → WhatsApp "Stored chats" shows "not
  encrypted" in the warning colour with the reason (keyring locked / none found / error). Once a
  keyring is there, the next start converts.
- Encrypted store, keyring locked: status `store_locked` (Account row "waiting for your keyring",
  Stored chats "locked"), nothing opens, no network. luneo-wa asks the keyring every 30 s (never
  making a key); once it holds a key that opens the stores (`crypt::key_opens`) it exits with code 75
  and luneod starts it again at once (not counted as a crash).
- Keyring unlocked but without the store's key (reset, or another key): `store_locked` with
  `key_lost` (Account row "key lost · unlink to start over", Stored chats "key lost"). No restart:
  only unlink (files and key go, the next link makes a new key) or the old keyring brings it back.
- Unlink: the device is logged out, the store files (also leftovers and demo media) and the key item
  are deleted. The next link makes a new key.
- Not encrypted: downloaded media and thumbnails (`media/`, `thumbs/`), voice clips in
  `~/.cache/luneo/voice/`; they stay 0600 in a 0700 dir. Deleted plain pages may survive on disk
  after the conversion (no LUKS).
- Status: luneo-wa's `status` carries `store {encrypted, on_disk, keyring, locked, key_lost, converted,
  error}` (keyring: ready, locked, absent, missing, error, off); introspect `.whatsapp.store`, `.setup.whatsapp.storage`. `luneo doctor`: keyring (running,
  default collection locked; checked with `busctl list` + `get-property`, never activated),
  keyring-pam (`pam_gnome_keyring` in `/etc/pam.d/greetd`), whatsapp-store. Report only.
- Guest tests: `LUNEO_WA_DEMO_STORE=1` in GUEST_ENV makes the demo keep its chats in files and create
  a real session store, keyed like the real one. The demo asks a keyring only inside a guest whose
  session bus is the guest's own (`LUNEO_GUEST` set and the bus address contains `luneo-guest`).
  `scripts/fake-secret-service.py --bus unix:path=$G/bus --state F.json` serves a fake keyring on
  that bus (state file re-read on every call: `locked`, `default`, items). Start it before luneo-wa:
  the guest bus otherwise D-Bus-activates the user's gnome-keyring (`--start`, times out after 5 s).

## Message actions: react, delete, forward, links (C1, 2026-12-17)
Mockup `mockups/c1-chat-actions` (the author picked B, F, D, L).
- **Menu**: right click on a message, or Enter with one message picked (click / Alt+↑↓) and an empty
  draft. Six quick reactions on top (1–6, click; the own one is outlined, the same one again takes it
  back), "+" / React… (E) opens the emoji picker in reaction mode, Forward… (F), Copy text (C), Delete
  for me (Del), Delete for everyone (Shift+Del, own messages only). Code: `luneod/src/chatmenu.rs`.
- **Delete**: Del on a picked message asks first; for own messages "for everyone" is preselected
  (Enter), M deletes for me only. WhatsApp's time limit for "for everyone" is the server's: a refusal
  comes back as a notification ("Couldn't delete the message for everyone").
- **Reply** (R, first in the menu, 2026-12-23): the quoted message sits above the input until it is sent; Esc or × drops
  it. Text, files (the first one) and voice messages can answer. `send`/`send_file` take `quote: <message id>` of the same
  chat; luneo-wa builds the context from its store. Quotes are stored with the message (`q_id`, `q_from`, `q_text`) and
  come as `quote {id, mine, sender, text}`; a click on one goes to the message. Files stored before 2026-12-23 got
  theirs when the store was upgraded; for texts, opening a chat asks the phone for its messages again (4 pages of 50 per
  opening, `chats.q_todo` = how far back it still has to go), and the answer fills in the quotes.
- **Forward**: a chat list over the messages; typing filters, Space marks (several), Enter sends to the
  marked ones (or the highlighted one). Media go from the stored protobuf (`forward_message`: same CDN
  blob, no upload), texts as forwarded texts. The copy lands in the target chat as an own message.
- **Links**: http(s):// and www. words in text messages, drawn in the accent colour and underlined; a
  click opens them with `xdg-open` (session launch) and the panel stays. Never `file:` or other schemes.
  Test hook `LUNEO_OPEN_CMD` (a command that gets the URL instead).
- **luneo-wa commands** (per-chat lane, `LUNEO_WA_SELF_ONLY` guards all but `delete`): `react {chat, id,
  emoji}` (empty emoji removes), `revoke {chat, id}`, `delete {chat, id}` (app-state sync
  `delete_message_for_me`, the phone follows), `forward {chat, id, to: [chats]}` → `sent: [{chat, id}]`.
  luneod names a message by chat + id only; luneo-wa reads from_me, the sender JID (groups) and ts from
  its store. Own actions get no event back, so luneo-wa applies them and emits `changed`; delete for me
  emits `deleted {chat, id}` (luneod drops the message: a reload keeps older shown ones). Deletes for me
  from the phone (`DeleteMessageForMeUpdate`) take the same path.
- **Reactions per person**: table `reacts (chat, id, who, emoji, seq)`, `who` "" for the user; `msgs.reaction`
  is the summary (each emoji once in order, then the count when more than one reacted: "👍❤️ 3"),
  `msgs.my_react` the user's own (`Msg.my_reaction`). A summary from before C1 is kept as one unknown
  person's reaction when the first new one arrives.
- Guest (demo, 2026-12-17): links in Familie (`f2b`) and Lena; link click → hook got the https URL;
  right-click menu, 1 = 👍, again 1 = removed; React… → picker → Enter reacts; Forward Mara's message →
  "le" → Enter → copy in Lena; Del → question → Enter (for everyone) → "deleted"; Del → M → gone.
  Not tested against the real account (needs the author, own chat: `LUNEO_WA_SELF_ONLY`).

## Tests
- Encryption (2026-12-13, guest c): plain demo store → fake keyring locked (plain, warning) → unlocked
  + restart (both stores converted, 9 chats / 141 messages intact) → restart (opens encrypted) →
  locked (`store_locked`) → unlocked (restart after ≤ 30 s by itself) → keyring reset (key item gone,
  then another key: `key_lost`, no new key, no restart for minutes) → unlink (files and key gone) →
  link with a locked keyring (plain) → no default keyring (`absent`, plain) → unlocked (converted).
  kill -9 during the conversion: plain store intact, leftover removed, converted on the next start.
  No Secret Service at all (own bus without activation): `absent`, plain.
- Dictation into the chat input (2026-12-13): `LUNEO_DICTATE_FILE`, chat open with the input focused,
  `luneo run dictate.start`: the text lands in the draft at the cursor (36 characters), a second
  dictation appends with a space; nothing is sent (the auto-send of `[dictation] send` only applies
  to the search/AI field).
- Guest: `GUEST_ENV="LUNEO_WA_DEMO_UNLINKED=1" scripts/guest.sh start`, then `luneo panel show
  setup`, `panel.type 'keys="whatsapp<enter><down><enter><enter>"'`, `luneo wait 'whatsapp.qr > 0'`,
  `luneo wait 'whatsapp.status == connected'`. Chats: `luneo panel show chats`,
  `panel.type 'keys="<down><enter>text<enter>"'`. Toast reply: `luneo --yes run notify.reply id=nN
  'text="…"'`. Snapshots `card-chats-*`, `card-setup-whatsapp{,-armed}-*`.
- Real account: only `scripts/wa-selftest.py` (own chat, counts only), run by the author.

## Open
- On-demand history for chats older than the initial sync (only chats with at least one stored
  message can ask the phone, see "Older messages from the phone").

## Group senders known only by a LID (2026-12-13)
- WhatsApp addresses many group senders by LID (`…@lid`), not by phone number. A name comes, in
  this order, from the address book (contacts, app state), push names (history and live messages),
  any alias of the LID (LID↔PN from history mappings, `sender_alt` of live messages); then the phone
  number of the LID or an alias.
- Still unknown LIDs of a group are resolved by luneo-wa (`resolve_lids`): first whatsapp-rust's
  local LID↔PN mapping (`Client::get_lid_pn_entry`), then, once per unknown sender and session, the
  group's member list (`groups().fetch_metadata`: participants carry LID and phone number). Triggered by a live
  message from an unknown LID (after it is stored) and by opening the group. The journal logs counts only.
- Whoever stays unknown shows as "Member XY": two characters from a hash of the LID, stable, so
  two unknown members stay apart; the LID itself never shows. The chat list preview keeps the
  whole label (first names elsewhere).
- Demo: the group "Familie" has a LID sender aliased to a contact (shows "Mara"), one with a push
  name ("Tante Ruth") and one unknown ("Member Y6").

## Reply drafts with confirmation (M17b, B-117)

The author's decisions (2026-12-11):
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

## Video player (2026-12-23)

ffmpeg delivers frames in bursts (measured gaps 7 to 51 ms at 30 fps), so showing each on arrival stutters. The viewer
keeps 3 to 8 frames and shows frame n at n / fps of its own clock; the full queue is what slows ffmpeg down. The sound is
a second ffmpeg, started with the first frame; the clock waits 85 ms for it. Frames have at most the video's own size,
the GPU scales them up. Measured after: gaps 32 to 36 ms, about a third of ffmpeg's CPU time.
