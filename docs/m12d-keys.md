# M12d – Key binds in setup

Decisions: SPEC 2026-12-04 (M12 grilling: "Keys: grouped by the modifier scheme, conflicts marked,
record a combo, action = luneo action / Hyprland dispatcher / command, optional description") and
SPEC 2026-12-05 (M12d details, Claude's call: KC asked for autonomous work, no mockup).

## Page
Setup → Keys lists every bind of the generated Hyprland config: luneo's defaults merged with the
user's `[[hypr.bind]]`.
- **Groups** follow the modifier scheme (SPEC 2026-12-04):
  - Super · frequent actions
  - Super + Shift · move, or the stronger variant
  - Super + Ctrl · system and luneo
  - Super + Alt · apps
  - More modifiers
  - Without Super
  - Mouse
- **A row** shows the description (or the action), with key caps on the right.
  - `code:N` keys show the symbol of the current keyboard layout: ß, ´, ^, 0 on KC's German layout.
  - A dot marks binds that differ from luneo's defaults.
  - Binds that are turned off are greyed out and marked "off".
  - "⚠ same keys" marks a conflict: the same physical keys written two ways (`code:20` and `ssharp`), or several binds on keys the user set. luneo's own double binds (Alt+Tab) are intended and not marked.
- **The first line** is "+ Add a key bind".
- **The detail strip** shows:
  - the action (`luneo panel`, `$ kitty`, `window.close { … }`) with its options (repeats, lock screen, on release);
  - whether it is luneo's default, changed, added or off, and what Delete does.
- **Typing filters** the binds by description, action and keys. On this page the search doesn't look
  through the Hyprland options.

## Keys
- ↑↓ / PgUp / PgDn move; Enter opens the form; Tab or ← goes to the navigation.
- Delete:
  - on luneo's default: turns it off;
  - on a changed bind: resets it;
  - on an added bind: removes it;
  - on a bind that is off: turns it on again.
- Form fields:
  - Keys: Enter records a new combination.
  - Runs: luneo command, shell command or Hyprland dispatcher. ←→ or Space switch.
  - The command or dispatcher, then Arguments (a TOML value; dispatcher only), then Description.
  - Three toggles: repeat while held, works on the lock screen, on key release. Space toggles them.
  - Save / Cancel.
- Form keys:
  - ↑↓ or Tab move between fields; typing goes into the text fields.
  - Enter saves from any field except Keys.
  - Esc closes the form without saving.
  - When the new keys are taken, the form warns "replaces: …". Saving replaces those binds.
- Adding a bind starts recording straight away.

## Recording
- The generated config defines a submap `luneo_record` that holds a single bind: Escape resets the
  submap, non-consuming.
- While recording, luneod switches Hyprland into that submap, so no bind fires and every key reaches the panel.
- When recording ends, luneod resets the submap. Recording ends on:
  - a key (lone modifiers don't count);
  - Esc;
  - the form closing;
  - the panel closing.
- If luneod dies while recording, Escape gets the user out.
- The recorded key comes from the seat's keymap (compiled on demand with xkbcommon), using the key's unshifted symbol:
  - Letters, digits, F-keys, XF86 keys and named keys (Return, Tab, arrows …) are written by name.
  - Punctuation, umlauts and dead keys are written by code (`code:20`), as the SPEC scheme asks.
  - Modifiers are written in the order SUPER, SHIFT, CTRL, ALT.
- Mouse binds keep their button: their keys can't be recorded. Change them in luneo.toml.

## Writing
- New action `keys.bind` (reversible, journalled, also an MCP tool).
  - Takes `binds: [{ keys, entries }]` and replaces the user's entries on each key combination (keys compared normalised).
  - `entries: null` removes the user's entries, so luneo's defaults apply again.
  - `{ unbind = true }` turns a default off.
  - Entries are checked: exactly one of luneo / exec / dsp, known option names only, and the dispatcher must be a dotted name.
- If Hyprland rejects the generated config (unknown dispatcher …), luneo.toml is put back and the action fails with Hyprland's message.
- Moving a bind to other keys is one journal entry: the new keys get the bind, and the old keys get the rest of their binds or `unbind`.
- Entries that equal luneo's defaults are not written (luneo.toml stays minimal).
- User binds on keys replace every default on those keys. That is the existing merge rule (docs/m12a-hypr.md).

## Other changes
- `KeyIn` carries Super (`logo`) and the raw key code.
- luneod keeps the seat's keymap as text (`update_keymap`).
- `panel.type` gained `<f1>`…`<f24>` and the modifier `M` (Super), e.g. `<MCA-f12>`. Synthetic keys have no key code, so they record names only.

## As built (2026-12-05)
- Tested by Claude:
  - On an isolated dev instance (`LUNEO_CONFIG` copy, `LUNEO_HYPR_DIR` in the scratchpad):
    - `keys.bind` add, unbind and rejected dispatcher; luneo.toml byte-identical after the undos.
    - Through the panel with `panel.type`: add (record Super+Ctrl+Alt+F12), rename, move to F11, delete; luneo.toml identical afterwards.
    - Moving Super+W (a default) to Super+Ctrl+Alt+F10: one journal entry (F10 entry plus `unbind` on W). One `luneo undo` restored luneo.toml byte-identically.
  - With the installed build: the submap is entered on Enter and left on Esc, again on Enter, and also when the panel closes while recording (`hl.get_current_submap()`).
  - Unit tests: German layout labels (ß ´ ^ 0), the unshifted key for Shift+1, ß by code, `ssharp` = `code:20`.
- Measured: luneod Pss_Anon 8.5 MB after opening setup (the same with or without the Keys page); idle 0.03 wakeups/s.
- Snapshots: `card-setup-keys-<theme>.pam`, `card-setup-keys-edit-<theme>.pam`.
- Not tested (needs KC's hands): recording real combinations with Super on the physical keyboard (wtype and luneo's virtual keyboard set no Super modmask, and binds don't fire from them, B-082).
- Still open: B-072. The F1 lookup reads `hyprctl binds`, so binds on `code:N` keys still show no key there. The Keys page shows them.
