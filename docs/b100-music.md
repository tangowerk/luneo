# B-100 – music player in the panel (2026-12-05)

KC: a minimal music player right in the panel, a simple search field, music from YouTube.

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
  URL with `--ao=null`. Playing through the speakers: KC.
