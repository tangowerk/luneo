# Games (B-198)

`luneo-games` (`crates/games`) starts games of old systems on a `[[beam]]` TV set. RetroArch is the engine.

- `luneo-games run FILE [--resume] [--system ID] [--norm pal|ntsc] [--screen NAME]`; `show FILE` says what it would do, `systems` lists the systems.
- `catalogue.rs`: per system the core, file types and for PAL and NTSC the mode with the console's own pixels, the picture's place, sound buffer, options.
- The system comes from the file's type (also inside a zip), the norm from the name ("(Europe)", "(USA)"), else from the system's preference.
- The mode is the `mode` in the TV's `[[beam]]`, put back when the game ends. `mode-NAME` in the state folder keeps it, so the next game puts it back even after a crash.
- `$XDG_STATE_HOME/luneo/games/`: `retroarch.cfg` (written at every start) and `options/SYSTEM/GAME.opt` (changes in RetroArch's menu stay, except
  what belongs to norm and picture). Saves and states are in RetroArch's own folders. Quitting saves the state, `--resume` goes on from there.
- Mega Drive and Master System: the core fills up the lines above and below (`overscan = top/bottom`), so the picture is exactly the mode's.
- RetroArch adds `video_viewport_bias_y` (default 0.5) of the free lines to the viewport's place: always set it to 0.

## Window
- `luneo-games` without a command. Systems left, covers right; a click opens the game's page (Start / Continue / Start again, TV norm). A game runs in its own
  transient unit (`luneo-game-TIME`) and goes on when the window closes; "Save and quit" sends its launcher SIGTERM (`running.json` in the state folder).
- `~/.config/luneo/games.toml`: `folder` (default `~/Games/Retro`; everything in it is in the list), `collections` (folders the search looks into, e.g. on a NAS).
  "Add" and dropped files are copied into `folder/SYSTEM/`; a dropped folder becomes a collection.
- `played.json`: last played, time, chosen norm. Covers: `covers/SYSTEM/`, from github.com/libretro-thumbnails (thumbnails.libretro.com was empty on 2026-12-23);
  only the list of a system's names and the chosen pictures are fetched, `LUNEO_GAMES_OFFLINE=1` turns that off.
- Checks: `--snapshot FILE WxH [find:WORDS|game:TITLE]`, `--find WORDS`, `--clicks MS:X,Y;…` (a headless luneo-wm takes no virtual clicks).
