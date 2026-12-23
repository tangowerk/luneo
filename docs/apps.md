# The optional apps (2026-12-23)

An optional app lives in `apps/NAME/`: its programs (crates of the workspace) and an `app.toml`. It ships in luneo's
package; the user turns it on and off in Setup → Apps (`[app.ID] on`). luneod holds no code of an app: it reads the
`app.toml` files at its start (`crates/luneod/src/optional.rs`) and shows entries, actions, settings and toasts from them.

- **Off:** the window closes, the service ends, and there are no entries, actions, timers or settings. The data stays.
- **Without `on`** an app is on where its state folder exists (it was in use), else off.
- **`core = true`**: it was a part of luneo before. The first luneod that sees it writes `[app.ID] on = true` for a user
  who has luneo already (a config or a journal); `~/.local/state/luneo/apps.json` lists the apps seen. New users: off.
- The interface has a version (`api = 1`, `luneo_proto::apps::API`). It is not a promise to others yet.

## Adding an app
1. `apps/NAME/` with the crates (listed in the root `Cargo.toml`) and an `app.toml`; `apps/podcasts` is the pattern.
2. Nothing else: `install-user.sh` and the PKGBUILDs take programs and `app.toml` from there.
3. `cargo test --release -p luneod optional` refuses an `app.toml` with a mistake.

## app.toml
| Key | Meaning |
|---|---|
| `api`, `id`, `name`, `about`, `words`, `glyph` | Version, id (state folder, config table, action prefix), texts, search words, Nerd Font glyph |
| `window` | Program of the window, also its app_id: `luneo-…`, never a path. None: the app shows itself elsewhere (Beam) |
| `used_by` | A section of luneo.toml (`beam`): with entries there the app is on without `on`. luneo-wm goes by the same rule |
| `core` | It was a part of luneo before it became an app (above) |
| `was` | Its section of luneo.toml before: `section`, `renamed` (old key = new key), `on`; with `keys` only these move and the section stays |
| `service` | Optional program behind it (below) |
| `[[action]]` | `name`, `summary`, `class` (default `read_only`), `params` (optional whole numbers), `guest = false` when a test guest must not run it, and one of: `window = true` (opens it; parameters become `--name value`, an open window gets the command `show`), `send = "cmd"` (command for the service with the parameters), `run = [args]` (runs the service's program once) |
| `[[setting]]` | `key`, `label`, `about`, `default` (on/off or a whole number), `choices` (numbers with names). In luneo.toml: `[app.ID] key`. A setting `notify` turns the toasts off |
| `[[timer]]` | `action` (a `run` action) every `minutes` (name of a setting; 0: never, at least 15) |

## The service
- Started on demand as a transient user unit (`luneo_proto::apps::start`); it ends by itself when it has nothing to do.
- Socket `$XDG_RUNTIME_DIR/SERVICE.sock` (`apps::socket`), JSON lines: `{"cmd", "req", …}` is answered by
  `{"ev": "reply", "req", "ok", "error"}`. luneod shows an error as a notification.
- Data in `$XDG_STATE_HOME/luneo/ID` (`apps::dir`).

`publish.json` there is what luneod shows without a running process; written by rename, read when it changed:

```json
{ "timer": true,
  "playing": { "pid": 1, "title": "", "artist": "", "cover": "/file", "paused": false },
  "entries": [{ "key": "3", "title": "", "detail": "", "words": "", "glyph": "play", "action": "open", "params": { "feed": 3 }, "idle": true }] }
```
`timer: false`: a timer has nothing to do. `playing` names the media player's process: its row shows these texts, and it
and music never play at once. `idle`: the entry is hidden while the app plays.

A `run` action prints toasts, one JSON line each; the first button is the click on the toast itself:

```json
{ "tag": "7", "title": "", "body": "", "icon": "/file", "buttons": [{ "label": "Open", "action": "open", "params": { "feed": 3 } }, { "label": "Play", "send": { "cmd": "play", "id": 7 } }] }
```

## The window
Asks luneod over its socket: `app.hello` (theme) and `app.pick` (`title`, `app`: the file dialog).
