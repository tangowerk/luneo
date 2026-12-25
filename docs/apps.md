# The features (2026-12-23)

A feature lives in `apps/NAME/`: its programs (crates of the workspace) and an `app.toml`. It ships in luneo's
package; the user turns it on and off in Setup → Features (`[app.ID] on`). luneod reads the `app.toml` files at its start
(`crates/luneod/src/optional.rs`) and shows entries, actions, settings and toasts from them. It holds no code of an app, but
for the exceptions named in [What of an app is in luneod](#what-of-an-app-is-in-luneod-and-why); a new app gets by without one.

A feature need not be an app: Dictation is a key and a service, without a window. The code, the folders and this page still say "app"
for any feature (`apps/`, `app.toml`, `[app.ID]`); what users read says "feature" ([glossary.md](glossary.md)).

- **Off:** the window closes, the service ends, and there are no entries, actions, timers or settings. The data stays.
- **Without `on`** an app is on where its state folder exists (it was in use), else off.
- **`core = true`**: it was a part of luneo before. The first luneod that sees it writes `[app.ID] on = true` for a user
  who has luneo already (a config or a journal); `~/.local/state/luneo/apps.json` lists the apps seen. New users: off.
- The first start of a new user opens Setup → Features.
- The interface has a version (`api = 1`, `luneo_proto::apps::API`). It is not a promise to others yet.

## Adding a feature
1. `apps/NAME/` with the crates (listed in the root `Cargo.toml`) and an `app.toml`; `apps/podcasts` is the pattern.
2. Nothing else: `install-user.sh` and the PKGBUILDs take programs and `app.toml` from there.
3. `cargo test --release -p luneod optional` refuses an `app.toml` with a mistake.

Names of actions are `noun.verb`: the noun singular and from `docs/glossary.md`, for a feature its id (`dictation.start`). A
renamed action keeps its old name as an alias in `crates/proto/src/names.rs`; it is translated as a call comes in, before the
rules about grants and confirmations look at it.

## app.toml
| Key | Meaning |
|---|---|
| `api`, `id`, `name`, `about`, `words`, `glyph` | Version, id (state folder, config table, action prefix), texts, search words, Nerd Font glyph |
| `window` | Program of the window, also its app_id: `luneo-…`, never a path. None: the app shows itself elsewhere (Beam) |
| `service`, `always` | Optional program behind it (below); `always = true`: it runs as long as the app is on, and again after a crash |
| `child` | luneod starts the service itself and that pipe is their only connection (below) |
| `explicit` | Only on with `[app.ID] on = true`: an old state folder doesn't turn it on (it opens ports) |
| `programs` | More programs its service starts; they end with the app |
| `data` | Its folder beneath `$XDG_STATE_HOME/luneo`, when that isn't the id |
| `mode` | A name `panel.show mode=…` and the hot corners know it by, besides the id |
| `private` | About people: agents can't change its settings |
| `used_by` | A section of luneo.toml (`beam`): with entries there the app is on without `on`. luneo-wm goes by the same rule |
| `core` | It was a part of luneo before it became an app (above) |
| `was` | `{ section, renamed, on, keys, part_of }`: the section of luneo.toml it had before it became an app; moved to `[app.ID]` once (copy: `luneo.toml.pre-apps`). `renamed`: old key = new key; `on`: whether it was on without saying so; with `keys` only these move and the section stays; `part_of`: the app it was a part of, off with that one (also a new `core` app) |
| `[[bind]]` | Default key binds as in `assets/binds.toml`, only `luneo = "run ID.action"` |
| `[[action]]` | `name`, `summary`, `class` (default `acts`: does something without undo or question; `read_only`: only answers, `reversible`, `irreversible`), `params` (`params.x = "what"`: an optional whole number; `params.x = { about, type = "text\|flag\|texts\|json\|number", required }`), `fixed` (parameters that are always the same), `guest = false` when a test guest must not run it, and one of: `window = true` (opens it; numbers become `--name value`; texts, and everything when the window is open, go to the service as command `show`, never into a command line), `send = "cmd"` (command for the service with the parameters), `run = [args]` (runs the service's program, without a service the window's, once; with `answers = true` a `send` or `run` action answers, below) |
| `[[setting]]` | `key`, `label`, `about`, `default` (on/off, a whole number or a text), or `action` (a button that runs one of the app's actions), `choices` (numbers or texts with names; a text without them is typed in Setup). In luneo.toml: `[app.ID] key`. A setting `notify` turns the toasts off |
| `[find]` | `words`, `label`, `action`, `param`: one of the words and a text in the panel's search (`music moebius`) is a row that runs the action with the text as `param` |
| `[[agent]]` | A coding agent luneo knows: `command` (its program), `label`, `icons` (names of its icon in the icon theme, the best first). Only `apps/agents`; `luneo-lookout` reads what its sessions do |
| `[[timer]]` | `action` (a `run` action) every `minutes` (name of a setting; 0: never, at least 15) |

## Parts of luneod that can be switched off
AI, Desktop access (MCP) and Recording have an `app.toml` too, but no programs of their own: their code is in luneod.
Dictation (`luneo-ear`) and Agent sessions (`luneo-lookout`, `luneo-agents`) have their programs, but the key, the display
and the typing, or the terminals, the dots and the toasts, are luneod's (its line to such a service: `optional/link.rs`). `[inside]` says what of luneod belongs to them (`crates/luneod/src/optional/inside.rs`).
Everybody else in luneod asks `optional::part("ID")`.

| Key | Meaning |
|---|---|
| `actions` | A name, a prefix (`"dictate."`), or a name with a parameter (`"capture.start mode=record"`): refused and unlisted |
| `modes`, `pages` | Views (`panel.show mode=…`) and Setup pages: closed, no entry |
| `commands` | Beginnings of `luneo …` commands: default key binds with them are gone (the user's own stay and are refused) |
| `sections` | Sections of luneo.toml whose settings the search leaves out |

What keeps running because of a setting (the AI providers) reads as off in
luneod's memory while the part is off (`mask`); the file keeps the user's values. Desktop access off also ends every
agent's access and refuses new ones; luneo's own AI keeps its tools.

### What of an app is in luneod, and why
The rule is: no code of an app in luneod. These are the exceptions; a new one needs a reason of the same kind and a line here.

| App | In luneod | Because |
|---|---|---|
| Desktop access | `ai/{mcp,surface,scope,seq,remember}.rs`, `capture/{agent,control,testmon,testwm,preview}.rs` | It is the way to luneod's own actions and decides who may use them |
| AI | `ai/{mind,look,window}.rs`, `setup_ai.rs` | Its tool calls run luneod's actions without a grant: only luneod can vouch for them. The conversation and the providers are luneo-mind's |
| Agent sessions | `agents.rs`, `agents/` | Which window is whose terminal, dots in the frame, toasts, what agents show the user. Reading the sessions is luneo-lookout's |
| Dictation | `dictate.rs`, `dictate/link.rs` | The held key, the display over everything, typing into the focused window. Sound and recognition are luneo-ear's |
| Recording | `capture/video.rs` | The compositor lets only luneod's children capture; pill, marker and toast belong to capturing. The recorder is luneo-rec |
| Network displays | `stream.rs`, `stream/`, `netdisp.rs` | Making displays and the person's input. The host is luneo-stream |
| Editor | `capture/edit.rs` | Opens it on what was just captured |
| Notes | `appinfo/{notes,note}.rs` | Only luneod knows the app in front and a terminal's directory, shows them in the frame, and decides what an agent may read |
| Games | `guide.rs`, a few lines of Setup | The controller's guide button works over every window |
| Beam | the action, and in luneo-wm `beam.rs`, `beam_sound.rs`, `priority.rs` | It sends the compositor's own frames |
| Music, Printers | their names in the tools for agents | – |
| Chats, Podcasts | nothing | – |

## The service
- Started on demand as a transient user unit (`luneo_proto::apps::start`); it ends by itself when it has nothing to do.
  One with `always` stays, and starts again when an update replaced its program.
- It hears `{"cmd": "settings", "settings": {…}}` when the user changed one, and `show` (above).
- Socket `$XDG_RUNTIME_DIR/SERVICE.sock` (`apps::socket`), JSON lines: `{"cmd", "req", …}` is answered by
  `{"ev": "reply", "req", "ok", "error"}`. luneod shows an error as a notification.
- Data in `$XDG_STATE_HOME/luneo/ID` (`apps::dir`).
- `luneo_proto::service` is all of this but the commands: `service::main`, `open` (socket, signals, umask), `next` (the next
  event, or that a wait is over), `Clients` (`say`, `tell`, `reply`). `luneo_proto::mpv` is mpv as its player. Pattern:
  `apps/podcasts/service/src/main.rs`. Only luneo-wa has a server of its own (tokio, and it checks who connects).
- Its window talks to it with `luneo_kit::link` (`Link::ask`, a new connection when the service comes back) and hears events of
  luneod with `Cx::follow`; `luneo_kit::desk::luneod` asks luneod once.

`publish.json` there is what luneod shows without a running process; written by rename, read when it changed:

```json
{ "timer": true,
  "playing": { "pid": 1, "title": "", "artist": "", "cover": "/file", "paused": false },
  "entries": [{ "key": "3", "title": "", "detail": "", "words": "", "glyph": "play", "action": "open", "params": { "feed": 3 }, "idle": true }] }
```
`timer: false`: a timer has nothing to do. `playing` names the media player's process: its row shows these texts, and it
and music never play at once. `idle`: the entry is hidden while the app plays.

`status` is a line for Setup → Features and `luneo doctor`, `warn: true`: it needs the user. `rows` are lines below the app there:
`{ "label", "about", "value", "action", "params", "confirm" }`; Enter runs `action` (one of the app's, or one of luneod's that its `[inside]` names), with `confirm` (`{ "question", "effect", "yes" }`, `yes` = the verb on the button) only after a yes in the approval popup. What must not be on the disk in
the clear goes to luneod's memory instead, with `app.publish` (Chats: its stores are encrypted, so are the names).

A `run` action prints toasts, one JSON line each; the first button is the click on the toast itself:

```json
{ "tag": "7", "title": "", "body": "", "icon": "/file", "buttons": [{ "label": "Open", "action": "open", "params": { "feed": 3 } }, { "label": "Play", "send": { "cmd": "play", "id": 7 } }] }
```

`category`, and `reply: { "label", "send" }` (a field to answer in; the text goes to the service as `text` of `send`).

With `answers = true` a `run` action's program gets the parameters as one JSON object on stdin and prints one line. Whoever
called it (CLI, agent, another program) waits for that line; `undo` makes a `reversible` action a step of `luneo undo`:

```json
{ "ok": true, "effect": "Office is the default printer", "state": {}, "undo": { "action": "set", "params": { "name": "Lab", "default": true }, "key": "default" } }
```
`{ "ok": false, "error": "…" }` otherwise. `key`: changes with the same one within two seconds are one step.
A `send` action with `answers = true` gets the same from the service: its reply carries `effect`, `state` and `undo` (within a
minute). `apps/printers` is an app of one program without a service, `apps/music` answers through its service.

### A service as luneod's child
Some things only luneod can do and no other program may ask for: `apps/stream` makes displays and puts a device's input in,
and luneo-wm lets only luneod's children capture the screen. With `child = true` luneod starts the service itself (again after
a crash) and both talk through its stdin and stdout, JSON lines: its `send` actions arrive there, it says `{"event": "publish",
"publish": {…}}` and `{"event": "toast", "toast": {…}}`; the rest is its own (`apps/stream/host/src/host.rs`, `crates/luneod/src/stream.rs`).
It ends with SIGTERM, or with luneod (its stdin closes). luneod's side is `crates/luneod/src/child.rs`, for every helper it talks to
that way (luneo-rec, luneo-cast, luneo-mind, luneo-stream).

## What luneod does for an app
Methods on luneod's socket (JSON lines `{"id", "method", "params"}`), each with `app: ID`; an app that is off gets nothing.

| Method | |
|---|---|
| `app.hello` | `theme`, `settings`, `ai` (the provider's name for this app), `speech` (speech to text is there) |
| `app.pick` `{title, multiple}` | `files`: the file dialog |
| `app.toast` `{toast}`, `app.untoast` `{tag}` | A notification as above, and taking it away |
| `app.publish` `{publish}` | What `publish.json` holds, in memory |
| `app.ai` `{system, prompt, for}` | `text`: one question without tools; `for`: another function of Setup → AI |
| `app.chat` `{app: "ai", do, …}` | only the AI's window: `state`, `focus`, `send {text}`, `chip {i}`, `drop`, `cancel`, `undo`, `new`, `history`, `open {id}`, `delete {id}`, `models`, `model {provider, model}`, `setup` |
| `app.transcribe` `{path}` | `text`: speech in an audio file |
| `app.screenshot` | `path`: the focused monitor; not while the screen is locked |
| `app.picture` `{monitor, w, h}` | `path`, `w`, `h`: an agent's test monitor as raw RGBA, at most that large; whoever asked deletes the file. No other monitor, and not while the screen is locked |
| `app.windows` | `monitors`, `views`, `windows`: what luneo-wm tells only luneod. This and the next also while the app is off (picture geometry); a coding agent's shell needs its grant |
| `app.window` `{id, do, monitor, on, size}` | `show` (on `monitor`), `focus`, `close`, `fullscreen`, `float` (`on`), `resolution` (`size` [w, h] in the window's own pixels, [0, 0]: as large as it is shown): for a launcher that places a game's window |
| `app.open` `{params}`, `app.setup` | The app's window; Setup → Features |

Actions of luneod itself run with `action.run`, as for the CLI.

The event `media` says what plays, whatever plays it, at every change and every second while it plays. It goes only to
clients that subscribed to exactly this name: `title`, `artist`, `player`, `playing`, `cover` (a file), `repeat`,
`position`, `length`, `volume`, `can_seek`, `stream` (where PipeWire can listen to it); null: no player.

The event `ai` goes the same way to the AI's window: who answers (`by`, `ready`), `busy`, `undo`, `waits` (what the user has to
confirm in luneo's popup), the context `chips` and `picture`, and the conversation: `chat`, `count`, and `turns` from turn `from` on
(the ones before haven't changed; a window that hasn't got them asks for `state`). `models: true`: a model list has arrived.

The event `agents` goes the same way to the Agents window, when it changes: `sessions` (with `phase`, `terminal`, `monitor`,
what each does), `ended`, `agents` (the installed ones) and `folders` for a new session.
