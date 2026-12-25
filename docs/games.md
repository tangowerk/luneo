# Games (B-198)

`luneo-games` (`apps/games`, a feature: docs/apps.md) starts games of old systems on a `[[beam]]` TV set, and Steam's games. RetroArch is the engine of the old ones.

- `luneo-games run FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME | --monitor]`; `show FILE` says what it would do, `systems` lists the systems.
- `catalogue.rs`: per system the core, file types and for PAL and NTSC the mode with the console's own pixels, the picture's place, sound buffer, options.
- The system comes from the file's type (also inside a zip), the norm from the name ("(Europe)", "(USA)"), else from the system's preference.
- The mode is the `mode` in the TV's `[[beam]]`, put back with its `shift` when the game ends. `mode-NAME` in the state folder keeps both, so the next game puts it back even after a crash.
- `$XDG_STATE_HOME/luneo/games/`: `retroarch.cfg` (written at every start) and `options/SYSTEM/GAME.opt` (changes in RetroArch's menu stay, except
  what belongs to norm and picture). Saves and states are in RetroArch's own folders. Quitting saves the state, `--resume` goes on from there.
- Mega Drive and Master System: the core fills up the lines above and below (`overscan = top/bottom`), so the picture is exactly the mode's.
- RetroArch adds `video_viewport_bias_y` (default 0.5) of the free lines to the viewport's place: always set it to 0.

## Window
- `luneo-games` without a command. Systems left, the games as a list right (last played, time, norm, screen; a click on a heading sorts); a click opens the game's page (Start / Continue / Start again, settings). A game runs in its own
  transient unit (`luneo-game-TIME`) and goes on when the window closes; "Save and quit" sends its launcher SIGTERM (`running.json` in the state folder).
- Start while another game runs: a question in the middle of the window (quit and start the other, only quit, cancel). The other one starts once the old launcher
  is gone, not when `running.json` is: the launcher still puts the TV set's mode back after that.
- Controller (`joypad.rs`, also for the geometry): cross or left stick go by place to every button of the page, A selects, B goes back, LB/RB change the
  system, LT/RT go a page on. The first press only shows the selection, a line below says what the buttons do until the mouse moves. The search needs a
  keyboard. The reader is a sleeping thread that lives only while the window has the focus; while a game runs (and doesn't rest) the window ignores the
  controller, as the game hears it too. On RetroArch's page nothing is selected by itself (it would be "Remove").
- `~/.config/luneo/games.toml`: `folder` (default `~/Games/Retro`; everything in it is in the list), `collections` (folders the search looks into, e.g. on a NAS).
  "Add" and dropped files are copied into `folder/SYSTEM/`; a dropped folder becomes a collection.
- `played.json`: last played, time, chosen norm. Covers: `covers/SYSTEM/`, from github.com/libretro-thumbnails (thumbnails.libretro.com was empty on 2026-12-23);
  only the list of a system's names and the chosen pictures are fetched, `LUNEO_GAMES_OFFLINE=1` turns that off.
- Checks: `--snapshot FILE WxH [find:WORDS|game:TITLE|pad:TITLE]`, `--find WORDS`, `--page game:TITLE`, `--clicks MS:X,Y;…` (a headless luneo-wm takes no virtual clicks).

## RetroArch (page of the window, `engine.rs`)
- Cores: a package's (`/usr/lib/libretro`) or downloaded ones in `~/.config/retroarch/cores`, which go first. From buildbot.libretro.com (nightly), checked against the
  CRC of the unpacked file in `.index-extended`; a checksum that differs from the server's means "newer". The one before stays in `cores/previous`.
- A missing core is offered on the game's page. RetroArch itself: `pkexec pacman -S retroarch libretro-core-info`.
- Files of the machines (`System.files`, Kickstarts): copied into RetroArch's `system` folder from `_bios`, `bios`, `BIOS` or `system` beside or up to two levels above a collection.
- `retroarch.cfg` is written at every start: our lines first, then whatever RetroArch saved at its last end (`kept`), except the players' buttons. So changes in its
  menu stay and count for all games, but never what luneo sets. "Reset" deletes the file. `engine.json`: soft pixels, whole steps (monitor only), frames per second.
- `luneo-games retroarch`: its menu without a game, on the monitor.

## Amiga
- Core PUAE; WHDLoad archives (`.lha`) start by themselves, it needs Kickstart 1.3 (A500) and 3.1 (A1200). Mode `288p50` / `240p60` with 720 pixels: hires, low
  resolution doubled. The core draws 287 (PAL) and 242 (NTSC) lines, the viewport has to have the same.
- Controller: LT/RT are the mouse buttons, both sticks move the mouse, View shows a keyboard (copy protection questions), Y is "up" for jumping.

## Arcade (`arcade.rs`, `probe.rs`)
- Core FBNeo, zip files with short names ("sf2.zip"). A zip is an arcade game by its folder's name (`by_folder`: arcade, fbneo), else by FBNeo's list when nothing else is known inside.
- Titles, year, maker, variants, upright or not: FBNeo's own list (15 MB from github.com/libretro/FBNeo, `dats/`), fetched when there are arcade games or a collection of
  them, kept as `arcade.tsv` in the state folder, renewed after 60 days. The search looks at title, maker, year and file name and shows main versions; the
  variants in the collection are on the game's page ("Versions"). Adding a variant copies its main version too: it may only hold what differs.
- What a board draws comes from the core: `luneo-games probe CORE FILE` (a process of its own: a damaged file may crash the core) loads the game and prints size, rate and
  rotation. FBNeo doesn't refuse a game with missing parts, it shows a page of 640x480 about it: the launcher tells it by the list's size.
- The mode is the board's own: `WIDTHxLINES@HZ` ("384x256@55"), for which `Scart::fitting` (luneo-beam-proto) computes a signal within the receiver's safe limits; the
  receiver gets whole timings and knows no names. 47 to 63 Hz, up to 288 lines, about 480 interlaced; other sizes are scaled to 720x480. A luneo-wm from before knows only
  names: the launcher then asks for `luneo restart-wm`.
- Upright games are on the monitor unless the TV set is chosen (`tv` in `played.json`); there 3:4 in the middle of 240 lines, softened.
- Picture position: per mode; without one the nearest rate's geometry counts. The page offers it after the first start (`board` in `played.json`).
- Buttons are FBNeo's own order: six buttons are X, Y, LB (punches) and A, B, RB (kicks); View is the coin, Menu starts.

## Xbox button
- luneod (`guide.rs`) listens to BTN_MODE alone (EVIOCSMASK: nothing else wakes it) and opens the Games window; `[app.games] guide_button`, Setup → Features. While the app is off nothing listens; a game that runs ends.
  While one of our games runs it opens the menu over the game (SIGUSR1 to the launcher); other full screen games keep it. Steam reads the controller too: its "Guide Button Focuses Steam" has to be off.
- Don't press it on a uinput pad in tests while the user's Steam runs: Big Picture opens on their screen. A guest listens only with `LUNEO_GUEST_PADS=1`.

## Menu over a game (`menu.rs`)
- `luneo-games menu OUTPUT retro|steam|bare|stuck TITLE`: a program of its own, started by the launcher on SIGUSR1 (`menu` in `running.json`: it knows the signal).
  An overlay surface over the whole screen (`luneo_kit::run_over`), rows by the screen's height so that it can be read at 240 lines; says the choice on stdout.
- It takes the controllers for itself (EVIOCGRAB on the event devices, `Reader::alone`), once no button is held: the game sees every release and nothing of what
  is pressed in the menu. luneod doesn't hear the Xbox button then either, so the menu closes itself with it.
- The game sleeps meanwhile: RetroArch by its own `PAUSE_TOGGLE`, Steam's by SIGSTOP to everything below Steam's `reaper` (`procs.rs`). Other programs' sound goes on.
- "Games": the game stays asleep (`phase` Rests) and the Games window comes; its "Continue" is SIGUSR2, the controller works there.
- RetroArch's profiles of controllers are copied without their menu button (`autoconfig` in the state folder) while the Xbox button is luneo's.

## Steam (`steam.rs`, `launch.rs`, `debug.rs`)
- The list comes from Steam's own files, without network: `appcache/packageinfo.vdf` (what the user has), `appcache/appinfo/*` (names, kind, controller, Deck),
  `steamapps/appmanifest_*.acf` (installed, loading), `localconfig.vdf` (last played, time), `appcache/librarycache` (covers). Installed games are found even
  if the inside formats change. Path of such a game: `steam:APPID`. `LUNEO_STEAM_ROOT` for checks.
- `luneo-games steam APPID`: starts Steam without its window if needed (unit `luneo-steam-TIME`, goes on afterwards), then `steam://rungameid`; follows Steam's
  `reaper SteamLaunch AppId=…`, brings the game's windows to the chosen screen (`tv` in `played.json`, the TV set keeps its desktop's mode), takes them out of full screen in their first 10 s
  (unless `full`; then a window of at least 960x540 that isn't full screen after 2 s is made so: Dead or Alive 5 only opens a window), leaves small windows (messages) their size (counted in the game's own pixels, whatever the monitor's scale), closes the window
  Steam opens for a start. SIGTERM closes the game's windows; after 10 s the menu offers "Force quit".
- Installing: through Steam's debug port (`-cef-enable-debugging`, 127.0.0.1:8080, JavaScript in the page `SharedJSContext`): `OpenInstallWizard`, `ContinueInstall`,
  while `window.open` does nothing, or Steam's dialog would show for a moment. Steam's defaults, no icon on the desktop. Licences, keys and errors go to Steam's own
  dialog (`steam://install/ID`), as does everything when the port isn't there: Steam started by hand, or `[app.games] steam_install` off.
- Stopping a download: pause, wait, then remove. Without the pause Steam writes the game's manifest once more after removing it.
- "Controller" → "Translated by Steam" is Steam Input for one game (`SetThirdPartyControllerConfiguration` 2, `UseSteamControllerConfig` in `localconfig.vdf`): the
  game sees an ordinary Xbox 360 controller. For games whose tables don't know a newer one (Sky Force: Xbox controllers by Bluetooth only with the product number 02e0).
- On the TV set (`look` in `played.json`, `Screen::look`): while the game runs `[[beam]]` gets `render` (the size the game draws in, default 1280x960; luneo-wm makes it
  fit the picture's area), `game_filter` (flicker filter over a fullscreen game, default light) and the mode 480i60 or 576i50. All of it is put back afterwards, also by the
  next start after a crash. Without `render` a game takes the TV set's pixels for square ones and everything is 11 % too narrow. A luneo-wm older than these keys
  would refuse luneo.toml, so they are left out while the running one isn't the installed one (`luneo restart-wm`).
- The overlay is opened through the port too (`SetOverlayState` 2); without it the menu has no such entry.

## Settings of a game
- Screen: TV set or monitor (`monitor` in `played.json`). On the monitor the picture is 4:3 and as large as fits, the sound goes to the default output,
  the TV's mode stays. There every game is a window unless "Size" says full screen (`full`). A Steam game's window of a fixed size would float: it gets a
  place like other apps (`give_place`, from 960x540 up), where luneo-wm makes it as large as fits in the same shape, black around it (`Win.own`). In full screen its picture keeps that shape too (`squeeze.rs`). RetroArch still opens full screen and is made a window after its
  first picture: opened as one it keeps a size of its own, and sizes sent earlier are lost. A window rule may send RetroArch to the TV set, so the launcher
  moves the window itself. For full screen it goes off and on again
  after that: luneo-wm leaves a full screen window its old size when it changes the screen.
- Resolution (Steam games in a window; `pixels` in `played.json`): a game takes its window's size for its resolution, so on a large monitor it draws millions of pixels and its menus are
  tiny; a smaller one chosen in the game is gone at once. The usual sizes up to the monitor's are offered before the start. The launcher tells luneo-wm once per window (`resolution`, from 960x540 up):
  the X window then has that many pixels whatever its place, luneo-wm shows its picture as large as fits (`Win.draws`, `squeeze.rs`) and turns pointer positions. Not for a window of
  a fixed size (it keeps its own), nor in full screen. X menus of such a game would open at the unscaled place; games draw theirs themselves.
- Picture position: `picture.json`, a `shift` per mode, because a TV set needs another one at 50 and at 60 Hz. While a game runs the arrows change the
  `[[beam]]` at once. A mode nobody moved has the `shift` of luneo.toml. One step sideways is 3/720 of the width (one or two pixels).
- Borders (`cut` in `played.json`, `Way.cut` in the catalogue): the C64's frame, the outer 8 pixels of the NES. The rest keeps its place on the TV set and its
  shape on the monitor. Mega Drive, Master System and SNES PAL only on the monitor: black on the TV set anyway, and games choose their number of lines.
- "RetroArch menu" in the menu over the game: the launcher writes `MENU_TOGGLE` to RetroArch's
  stdin (`stdin_cmd_enable`; the network interface would be open to the whole network). Core options changed there stay with the game.
- Controller: `pad.rs`, `pads.json`: default per system, changes per system, then per game. Written as RetroArch's remap file (`remaps/`); keys of the C64 are
  options of VICE (`vice_mapper_*`). Button 0 is the joystick's fire there, so a key on A goes over the unused L3.
- RetroArch's network gamepad goes past the remap file: test buttons with a uinput pad and the real `autoconfig` folder.
- `LUNEO_GAMES_EXTRA`: more lines for RetroArch's configuration, for checks (`audio_driver = "null"` for runs on the monitor).

## Geometry of the desktop on a TV set
- Setup → Monitors → the TV set → "Picture geometry", or `luneo-games geometry [--screen NAME]`: a test picture on the TV set, by arrow keys (Shift: larger
  steps) or controller. Saved per mode as `[beam.geometry.<mode>]` in luneo.toml: `area = [left, top, width, height]`, `pincushion`, `trapezoid`, `slant`, `bow`.
- luneo-wm (`beam.rs` `picture`) always sends the mode's whole picture. The screen has the size of the area, the rest is black: a pixel stays a pixel, the
  receiver doesn't switch. The bends move the ends of each line (about 0.9 ms per picture); they never mix lines, only the flicker filter does.
- Flicker filter: `flicker_filter = "off" | "light" | "strong"` (default off: full sharpness) in `[[beam]]`, Setup > Monitors, action `monitor.beam`. Only in interlaced modes and never
  over a fullscreen game (content type game, or started by Steam; that has `game_filter`). `calmed` in `beam.rs` mixes neighbouring lines in linear light on the sending thread.
- Rotation and bent upper/lower edges are left to the TV set for that reason. Games have modes of their own, without geometry.
- Games nobody moved take the middle of the area as their position when the rate is the same (`shift_of`).
- While it is open the mode's geometry is out of luneo.toml; `geometry-NAME` in the state folder keeps it for the next start after a crash.
- A TV set left of a monitor keeps touching it whatever its width is (`screens.rs` `dock`), so the pointer always finds the way over.
- A luneo-wm older than the setting would refuse the whole file: the command asks for `luneo restart-wm` when the running one was replaced.

## Lag test
- Setup → Monitors → the TV set → "Lag test", or `luneo-games lag [--screen NAME] [--monitor OUTPUT] [--camera FILE]`: how much later than a monitor the TV set
  shows a change. Needs a camera with 90 or more uncompressed (YUYV) pictures per second that sees both screens; the fastest size is taken (the next one if it fails), C takes the next one.
- Both screens light up in turns until their patches are found in the picture (`lag/measure.rs` `find`), then together with one flush, at random times.
  The patch is a one-pixel subsurface, so nothing is drawn for a change. The windows call themselves games: real full screen, no flicker filter, VRR.
- Flat screen: the brightness of the first frame tells the time within it. Tube: the centre of the light of its first field. Good to about 2 ms after 60 changes.
  The monitor's patch gets darker when it dazzles the camera. The times "until the light" have the camera's own delay in them, the difference doesn't.
- `--simulate 15,32` makes up a camera and two screens with these latencies in ms (checks without hardware). `--record FILE` keeps the
  reduced camera frames as JSON lines (what `find` and `rise` got), `--seconds N` ends by itself; every step is told on stderr. At the end it also says when the compositor
  put each change out (presentation-time): what comes before that is the computer, after it the screen.
- A lost frame is told by the driver's frame number, not by the time stamps: the USB camera stamps in steps of 4 ms (4, 4, 4, 8 at 200 pictures per
  second), so `rise` puts the times on a straight line first.
