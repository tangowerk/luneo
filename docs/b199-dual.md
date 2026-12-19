# B-199 step 3: dual view

Builds on step 1b's dual view (two apps per monitor, keys, swap, ratio; docs/b199-stage.md) with
the parts of mockup b199-views ("Doppelansicht").

## Divider (luneo-wm, crates/wm/src/divider.rs)
- A grip (3×44 px) in the middle of the gap between the two apps; under the pointer and while
  dragged it grows to 80 px and takes the theme's accent; the pointer shows col-resize.
- The grab area is the gap plus 3 px into each app, at least 10 px wide (`[look] gap = 0` works).
  It only counts where nothing floats above the gap (a dialog, a floating app, a top layer).
- Dragging moves the split; it snaps to 50:50, 60:40 and 70:30 (and mirrors) within 14 px. A
  double click puts it back to 50:50. No app hears the press, and focus doesn't follow the
  mouse while the divider has the pointer.
- Each monitor keeps its split across restarts: `$XDG_STATE_HOME/luneo/view-ratios`
  (`key<TAB>ratio`), also for Super+−/+ and `app.ratio`.

## Ratio (luneod, crates/luneod/src/dualview.rs)
- luneod reads the split from the two tiles' places; when it changes with the same two apps,
  a small accent tag ("62 : 38") shows below the middle of the divider for 0.9 s. Half-told
  changes (places arrive window by window) are skipped.

## Dragging an app from the list
- A press on an app in the frame's list shows it on release (as before); moving 8 px makes it a
  drag. Over the app area a drop zone shows where it goes, the app's name follows the pointer:
  - one app shown: the outer 30 % on either side put it beside (left or right), the middle
    replaces the shown app;
  - dual view: it replaces the half under the pointer; dragging one of the two shown apps onto
    the other half swaps the halves.
- Letting go elsewhere does nothing. Only the list's own monitor takes drops for now.
- Done with luneo_wm_v1 v29 requests in order (`show_app`, `swap`): no protocol step.
