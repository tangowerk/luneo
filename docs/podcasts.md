# Podcasts (2026-12-22)

An optional app: `docs/apps.md` has the interface with luneod, `apps/podcasts/app.toml` what it offers there.

Two programs, like Chats: `luneo-podcasts` (`apps/podcasts/window`, on `crates/kit`) is the window, `luneo-pod`
(`apps/podcasts/service`) the service that holds the data and plays. Nothing runs while no podcast plays and no window is open.

## Service
- Started by the window or luneod (`luneo_proto::apps::start`) as the transient user unit `luneo-pod`; nothing to
  enable. Socket `$XDG_RUNTIME_DIR/luneo-pod.sock`, JSON lines. It ends 4 s after the last client when nothing plays,
  a paused episode without a window ends after 10 min (the position is kept).
- Data: `$XDG_STATE_HOME/luneo/podcasts/` with `podcasts.db`, `covers/`, `files/` (downloads) and `publish.json`, which
  luneod reads for the search and the media row, so it needs no connection.
- Feeds: RSS with ETag; chapters from Podlove, a chapters file or times in the notes; transcripts (VTT, SRT, JSON,
  HTML) when the feed names one. Search: Apple's public directory (only the search words go out). A pasted feed, web
  page or Apple link works too. OPML in and out.
- Playback: mpv with mpv-mpris (media keys, media row). The next queue item is already in mpv's playlist. "Shorten
  silence" detects pauses (`silencedetect`) and runs through them at speed 4.
- A heard download is deleted. An episode counts as new only when it appears after subscribing or importing.
- `luneo-pod --check` fetches all feeds once and prints toasts for new episodes as JSON lines.

## luneod
- `[app.podcasts] notify = true`, `check_minutes = 60` (0 = never): runs `--check`; a notification per new episode with
  Play and Queue, many at once are bundled. Do-not-disturb applies.
- Search: podcasts by name, and "Continue listening" while none plays; it plays without a window.
- Actions `podcasts.play`, `podcasts.open`, `podcasts.check`.
- A podcast and music never play at once: whichever starts pauses the other. Browsers don't pause a podcast (any
  muted video would); a podcast pauses them. luneod ignores playerctld, which only mirrors the active player.

## Tests
`LUNEO_POD_AO=null` keeps mpv off the speakers and must be in the environment of whoever starts the service.
`LUNEO_POD_DIRECTORY=URL` replaces Apple's directory.
