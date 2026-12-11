# M8b – clipboard history, emoji, media keys

## Colour glyphs (renderer)
- `crates/render/src/lib.rs`: glyphs of fonts with colour tables (CBDT/COLR/sbix, checked once
  per font) are rasterized by swash as RGBA, premultiplied and drawn as image quads (texture
  slots shared with images). Keys `0b11 << 62 | n` (raw notification images use `0b10 << 62`);
  they take part in LRU trimming and are rasterized again after a trim.
- Texture slots and pending uploads moved into `Content`, so a `Canvas` can allocate them.
- `NotoColorEmoji.ttf` joined `FONT_FILES`; fontdb memory-maps it: ~0.5 MB PSS after the emoji
  picker drew a page of emoji.

## Clipboard (`crates/luneod/src/clipboard.rs`)
- `ext_data_control_manager_v1` → data device on the seat. Every `selection` offer is read
  once through a non-blocking pipe on the loop (3 s timeout, 1 MB text / 20 MB image limit).
  Kept: text (`text/plain;charset=utf-8`, `text/plain`, `UTF8_STRING`, …), else PNG/JPEG.
  Skipped: offers with `x-kde-passwordManagerHint`, empty text, undecodable images.
- History: `$XDG_STATE_HOME/luneo/clipboard/index.json` (id, kind, mime, bytes, time, 400-char
  preview, size, hash) + `<id>.txt|png|jpg`; dir mode 0700. An equal copy (hash) moves to the
  top. Limits 200 entries / 50 MB images, oldest out. The index is in memory only while needed
  (dropped when the clipboard picker closes).
- Our own sources serve `send` from a thread (file read or bytes), so a slow reader never
  blocks the loop; reading back our own selection is fine (dedupe).
- Paste: clipboard **and** primary selection get the entry (foot/alacritty/ghostty paste the
  primary selection on Shift+Insert), then after 150 ms (palette gone, focus back) a
  `zwp_virtual_keyboard_v1` with a two-key keymap (Shift_L, Insert) sends Shift+Insert.
- Palette Ctrl+V and the AI view's Ctrl+C use the same code (`read_text`, `copy_text`):
  luneo no longer calls wl-copy/wl-paste.

## Palette modes
- `Mode::Clipboard` (Super+Ctrl+V): list 330 px + preview (text up to the box, images fitted
  whole). Enter paste, Ctrl+C or Ctrl+Enter copy, Del delete. The list refreshes when a copy arrives.
- `Mode::Emoji` (Super+Ctrl+E): `assets/emoji/emoji.tsv` (1923 emoji, no skin-tone variants,
  English + German CLDR keywords, 223 KB) read from the data dirs when the mode opens and freed
  on close. Ranking adds a bonus for whole keywords and word starts (`herz` → hearts, not
  Herzegovina first); with an empty query recently used emoji come first (frecency).
  Insert = sensitive clipboard + Shift+Insert, like the Omarchy picker.

## Media (`crates/luneod/src/media.rs`)
- Private session-bus connection; `ListNames` + `GetNameOwner` + `GetAll` per
  `org.mpris.MediaPlayer2.*` at start and on `NameOwnerChanged`; `PropertiesChanged` accepted
  only from the player's unique name.
- Active player: playing before paused, then the latest start of playback.
- `media.control cmd=play-pause|next|previous` (CLI `luneo media …`, XF86Audio* binds):
  method call without waiting for a reply; play-pause flips the shown state at once. For 3 s
  after a key, changes of that player (next track) refresh the OSD.
- OSD kind `Media`: 380 px box, 44 px cover (local `file://` art only; else a note glyph), title
  over artist, play state. Info panel: media row on top of the column with ◀◀ ⏯ ▶▶ buttons.

## Memory
- `mallopt(M_MMAP_THRESHOLD, 1 MB)` at start: glibc otherwise raises the threshold after the
  first freed wallpaper buffer and keeps later ~20 MB decode buffers in the worker's arena,
  which `malloc_trim` can't shrink (luneod sat at 58–77 MB after a few image decodes).
  Plus a trim 1 s after large uploads and when the emoji/clipboard picker closes.
- luneod PSS (two outputs, wallpaper, mpv test player): 21.7 MB after start, 23.0 MB after
  emoji picker, clipboard picker with a 3440×1440 image, media OSD and background picker
  (M8a measured 25.9 MB after start).

## Tests
- Unit: history dedupe/prune/persist, MIME choice, PNG size, keyword ranking, percent decoding.
- Live: copy text/image → history; palette paste into foot (`stty -icanon`) arrives; Ctrl+V into
  the palette query; mpv with mpv-mpris (`--ao=null`, opus file with title/artist) shows in OSD
  and panel; `panel.snapshot` renders `palette-clipboard-*`, `palette-emoji-*`, `osd-media-*`.
