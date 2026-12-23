# B-100 – Music

Since 2026-12-23 Music is an optional app with programs of its own (`apps/music`, `docs/apps.md`); luneod keeps only
what concerns every player (MPRIS, the player in the frame, media keys).

- `luneo-tunes` (`service`): search and streams with yt-dlp, the queue, one mpv per play, followed over its JSON
  socket. Transient user unit; it ends 20 s after the last window when nothing plays, and lives through a restart of
  luneod. `publish.json` says what plays (mpv's pid, title, artist, cover).
- `luneo-music` (`window`): what plays (any player), the queue, the search, the visualizer. What plays comes from
  luneod's `media` event (subscribe to `media`: at once, on every change and each second while something plays; not sent
  to those who follow all events). Buttons, seeking and volume are `media.*` actions.
- The visualizer captures in the window's process, and only while its frames are shown. `luneo_kit::App::over` draws it
  over the kept window.
- Tests: `LUNEO_MUSIC_AO=null` (never the real speakers), `LUNEO_MUSIC_YTDLP=PROGRAM` (a fake yt-dlp).

The rest is the log of how it came about, when it was a page of the panel.

## 2026-12-05: a player in the panel

The author: a minimal music player right in the panel, a simple search field, music from YouTube.

- Panel mode `music` (search entry "Music", `luneo panel music`, hot corner choice "Music").
  Typing searches YouTube 500 ms after the last key (Enter at once): `yt-dlp --flat-playlist -J
  ytsearch15:<query>` in a thread, results over a calloop channel. Rows: title, channel ·
  duration, tag YOUTUBE.
- Enter plays the picked track and the ones after it: `mpv --no-video --ytdl-format=bestaudio/best
  URL…` (one process, a playlist). mpv-mpris puts it into the dashboard's media row (pause,
  skip, media keys). The top row "Stop" ends it; undo of `music.play` stops too.
- Actions: `music.search {query}` (results in introspect `.music`, the mode lists them),
  `music.play {tracks}`, `music.stop`.
- Packages: yt-dlp, mpv, mpv-mpris (docs/system-requirements.md, optdepends).
- Checked 2026-12-05: search via `music.search` + snapshot (15 results); mpv streams a YouTube
  URL with `--ao=null`. Playing through the speakers: The author.

## Repeat and own scope (same day)

- The media row has a repeat button when the player offers MPRIS `LoopStatus` (mpv-mpris does):
  off → whole list → this track → off (`media.control cmd=repeat`). Accent when on, the
  repeat-once glyph for a single track.
- mpv runs in its own transient scope (`systemd-run --user --scope --unit=luneo-music-<ms>`; the
  pid stays mpv's): restarting luneod no longer stops the music. `music.stop` / a new play end any
  luneo mpv by its `--title=luneo music` argument, also one an earlier luneod started.

## Faster start (2026-12-10)

The author: the music took too long to start. Measured from Enter to audio (guest, mpv `--ao=null` with
a log file via `MPV_HOME`): 6.6–8.2 s. yt-dlp needs ~2 s, then mpv's ytdl hook logs "Waiting
4.00 seconds for the stream to become available": yt-dlp reports `available_at` ≈ request +
6–7 s on every format (no player client avoids it; `android_vr` only offers 360p format 18,
which stays 403), and a request before gets HTTP 403. Probing the address every 250 ms showed it
is served ~4.5 s after the request, ~2 s before `available_at`. The wait differs per video and
request: "Let It Be" got 17–31 s.

- luneo resolves streams itself (`yt-dlp --no-playlist -f bestaudio/best -J`, a thread each, at
  most 4): the first 3 results as soon as they are shown, the selected one on ↑↓, and the played
  one if it isn't resolved yet. The thread then tries a one-byte range request every 250 ms (2 s
  timeout each: one try hung ~20 s with the default 15 s) until YouTube serves the address.
- Enter on a resolved track starts mpv with the address directly (per-entry options
  `--{ --force-media-title=… --user-agent=… URL --}`, the following tracks as watch URLs); mpv's
  audio then starts in ~0.05 s. A track still resolving shows "Stop · starting: …" in the
  Playing row and starts once served (up to 45 s: mpv starting over would wait again); a failed
  resolution hands over to mpv at once. Channels and playlists stay with mpv.
- Introspect `.music.starting/resolved/resolving`; the journal logs "stream served after N ms of
  tries" and "playing ID (stream resolved ahead | mpv resolves)".
- Result (guest, 2026-12-10): Enter at once 4.4–5.0 s, after 2 s of looking 2.5–3.0 s,
  `music.play` of an unresolved track 5.1 s; "Let It Be" 13.1 s (YouTube's longer wait).
- Open: the next tracks of the playlist still go through mpv's ytdl hook, so a pause of
  YouTube's wait sits between tracks.
