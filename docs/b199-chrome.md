# B-199 step 4: Chrome as luneo's page engine

Every browser tab is an app of its own in luneo: no tab strip, no toolbar. Chrome draws the
page, luneo is everything around it. Step 4a builds the bridge; step 4b adds the browser
controls in the status line, the keys, bookmarks, history, downloads and site icons. The
extension is installed by policy (see "Installed by policy").

## Parts
- **Extension** (`assets/browser-ext`, Manifest V3): moves every tab of a tabbed window
  into a window of type `popup`. On Wayland such a window has neither title bar nor location
  bar. This also covers tabs that are already open when it starts. It reports the following,
  and runs `open`, `navigate`, `back`, `forward`, `reload`, `close` and `sync`:
  - tabs: id, window, url, title, favicon, loading;
  - the tab a tab was born from;
  - the size such a tab wants.
- **Native Messaging host**: Chrome starts `luneo` with the extension's origin
  (`chrome-extension://…/`) as its argument. `luneo` relays both ways
  (`crates/luneo/src/browserhost.rs`):
  - messages from the extension become luneod's `browser.event` requests;
  - luneod's `browser.cmd` events go back to the extension.

  The extension connects again when the host goes away, for example after a luneod restart.
- **luneod** (`crates/luneod/src/browser.rs`):
  - It writes the host manifests to `~/.config/{google-chrome,chromium}/NativeMessagingHosts/dev.luneo.browser.json`.
    A guest desktop writes them into its own data folder instead.
  - It pairs Chrome windows with luneo-wm windows: the app id is `chrome-<extension id>-<profile>`,
    the title is matched first, then the order the windows came in.
  - In the list, a browser app is shown by its site, with the page title below. Its place
    key is `web:<host>`.

## Tabs born from a tab
- **Tabs (B-217):** a link opened in a new tab (target=_blank, middle or Ctrl click) and Ctrl+T become
  tabs of the app they came from. luneo-wm (luneo_wm_v1 v35 `set_tab`, `show_tab`) keeps them in one
  app: it takes one place in the list and shows one tab; the other tabs are hidden (suspended).
  - Shown as rows under the address in the browser block (favicon and title, the shown one with its ×,
    a dot while loading, a speaker while playing), at most 6, then "+ N more" (the address popup lists
    them all), and "+ New tab". Other browser apps show "· N tabs" under their name.
  - The app keeps its first tab's site, icon and place key.
  - Ctrl+Tab and Ctrl+Shift+Tab show the next and the previous tab. Ctrl+W closes the tab shown; its
    neighbour shows. The last tab closes the app.
  - Ctrl+T's popup: Enter opens a new tab at the end, Ctrl+Enter a new app. Ctrl+N opens a new
    app with Chrome's new tab page.
  - Link tabs go right after the tab they came from. Chrome reports a middle click like any link in a
    new tab, so every link tab shows at once for now.
  - Nothing is saved: groups come back after a luneod restart (the extension still knows each tab's
    opener), not after a Chrome restart. Tabs moved by hand go back to their opener's app then.
  - With the mouse (step 2, `tabdrag.rs`, `browser/tabs.rs`): a tab row dragged within the rows moves
    the tab; onto another website app in the list it joins that app (shown there); onto another
    app's entry or below the list it becomes an app of its own at that place (hidden); out into the
    app area it becomes an app of its own shown there (the dual view's drop zones). A website app
    dragged onto another joins it with all its tabs. A row's right-click menu: "Open as own app"
    (shown in its place), "Close". The menu closes on any other click or when the pointer leaves
    the frame.
- `window.open` with a size of the page's (a login popup) lies over the app it came from (luneo_wm_v1
  v30 `set_parent`: a dialog of that window). It doesn't appear in the list, shows and hides with its
  app, and closes with it. Size: the page's own.
- Chrome sets no `openerTabId` across windows. The extension takes the source from
  `webNavigation.onCreatedNavigationTarget`; a tab it moved out of a tabbed window is a tab, a popup
  window Chrome made at the page's size is an overlay.

## Opening pages
- An address typed into luneo's search (`https://…`, `example.org/x`, `localhost:8080`, or a
  host with a common ending) gets an "open" row on top. Enter opens it as a new app. Web
  searches (`?…`) open the same way.
- If the extension is not connected, luneod starts the browser with the address: the first of
  `google-chrome-stable`, `google-chrome` and `chromium`, or `$LUNEO_BROWSER` (a command
  line). A guest desktop only starts `$LUNEO_BROWSER`, never the user's own browser.

## Chromium pitfalls found here
- Chromium keeps an unpacked extension's worker script cached by its name. It also refuses to
  start a worker whose version did not rise (`DidStartWorkerFail … 18`). luneod therefore
  names the worker after its content (`sw-<hash>.js`) and counts the version up with every
  change (`build` file next to it).
- Branded Chrome 137+ ignores `--load-extension`. Chromium still loads it with
  `--disable-features=DisableLoadExtensionCommandLineSwitch`.

## Step 4b: around the page
- **Status line** (`frame.rs` `paint_web`), shown while a browser app is in front on that monitor:
  - back, forward and reload (reload in the accent while the page loads);
  - the address: a lock (green for https, an open lock in warn for http), the host bright, the
    rest muted. A click opens luneo's search with the address selected, with "open here" (same
    app) and "open as new app";
  - the star at the address's end: bookmarks the page in Chrome's "Other bookmarks", or takes
    its bookmarks away.
- **Keys** (`browser/keys.rs`), bound in luneo-wm only while a browser app has the keyboard and
  luneo's search doesn't: Ctrl+L edits the address, Ctrl+T opens the address popup for a new tab, Ctrl+W
  closes the tab, Ctrl+Tab and Ctrl+Shift+Tab go to the app's next and previous tab, Ctrl+N opens a new app. Pages don't get
  these keys.
- **Bookmarks and history** (`browser/pages.rs`, permissions `bookmarks`, `history`): the
  extension sends all bookmarks and the last 90 days of history (at most 3000 pages) when it
  connects, the bookmarks again on every change, and each visit. luneod keeps them in memory only.
  The search shows them in the groups "Bookmarks" (at most 6 rows) and "History" (at most 5),
  matched on title, host and path. Enter opens a page as a new app; while an address is being
  edited (Ctrl+L, a click on the address) it opens in that app instead.
- **Downloads** (permission `downloads`): a chip in the status line with the file name and the
  progress (several running: their count). A finished download stays for a minute with a tick,
  a failed one with a warning. A click opens the newest download's folder.
- **Site icons** (permission `favicon`): once a tab has a favicon of its own, the extension
  reads it from Chrome's cache (`_favicon/?pageUrl=…&size=64`) and sends it as a PNG. luneod
  stores it as `~/.cache/luneo/site-icons/<host>@<hash>.png` and uses it as the app's icon in the
  list and on the start page.
- **Message size:** luneod reads a request as one line of at most 64 KiB and drops a client that
  sends a longer one. The extension sends long lists in parts under 48 KB (`reset` on the first,
  `done` on the last), skips larger icons, and `luneo` drops a single message that is still too
  long instead of losing the connection.
- **Other extensions' tab groups:** tab groups exist only in tabbed windows. Claude in Chrome
  opens a normal window and puts its tab into a group right away. The extension therefore lets a
  new tab settle for 400 ms and leaves grouped tabs, and every window that holds a group, alone.

## Chrome kept warm (B-212)
- Chrome on Linux has no background mode: `--no-startup-window` alone exits at once, and Chrome
  ends with its last window. Its extensions (luneo's, Claude in Chrome) are then unreachable, and
  the next window is a cold start.
- With Setup → Default apps → "Keep Chrome warm" (`desktop.warm_browser`, default on), luneod
  starts Chrome as `--no-startup-window --keep-alive-for-test` in its own scope
  (`app-luneo-chrome-warm-*`): it runs without a window, and closing the last window leaves it
  running. A Chrome the user starts joins it (same profile, Chrome's singleton).
- luneod watches the Chrome that holds the profile's `SingletonLock` (pidfd), also one the user
  started or one from before a luneod restart. When it ends, a warm one starts after 3 s. Three warm
  starts in a row that end within 30 s stop it until the setting changes or luneod restarts.
- Turned off, a warm Chrome without windows ends; one with windows keeps running until quit.
- Measured in a fresh test profile (2026-12-21): about 150 MB PSS without a window, 4 ms CPU in
  30 s idle; a new window in about 210 ms warm against 350 ms cold. A real profile with extensions
  costs more and gains more.
- `--keep-alive-for-test` is a Chrome test switch. If a Chrome release drops it, the warm Chrome
  ends at once and the three-failures rule stops the attempts.
- A guest desktop never starts the user's Chrome: only with `LUNEO_WARM_BROWSER_DIR` (a test
  profile).

## Starting Chrome from luneo
- Chrome's own new window comes with its tab strip and toolbar. The extension takes the tab out only
  after its settle time (400 ms, for other extensions' tab groups), so that window flashed up first.
- The launcher entry (and its "New Window") therefore goes through the extension
  (`browser/launch.rs`): a plain window with Chrome's new tab page. Entries with switches of their own
  (incognito, another profile) start as they are.
- Chrome not running: luneod starts the warm Chrome at once and opens the page when the extension says
  hello; links do the same. No hello within 2.5 s: the browser starts the ordinary way.
- Measured in the guest (2026-12-22, new tab page, request to the plain window drawn): ~575 ms before,
  ~65 ms now; ~350 ms when Chrome was not running.
- Ctrl+N in a browser app takes the same way (`browser/keys.rs`); Ctrl+Shift+N (incognito) stays Chrome's.
- A window Chrome opens itself (`google-chrome` in a terminal, its menu's "New window") still shows its tab
  strip until the extension has moved the tab.

## Installed by policy (2026-12-22; replaces developer mode)
- `ExtensionSettings` with `installation_mode: force_installed` and a `file://` update manifest installs the
  extension, also on a Linux without central management (Chrome 158, Chromium 159). Chrome shows "Managed by your
  organization". The policy covers the extension only.
- **Package:** `/etc/opt/chrome/policies/managed/luneo.json`, `/etc/chromium/policies/managed/luneo.json`, the
  signed `luneo.crx` and `update.xml` in `/usr/share/luneo/browser` (root-owned).
- **scripts/install-user.sh:** the same two files in `~/.local/share/luneo/browser`; once
  `sudo scripts/install-browser-policy.sh` (`zz-luneo-dev.json`, sorts after the package's and wins).
- **Signing:** `scripts/sign-browser-ext.sh` after every change, with a higher `version` in the manifest. It writes
  `assets/browser-ext/dist` (committed; a test fails when it doesn't belong to the sources). The private key is not in
  the repo; the id `ghjmeofjflljpjkmemmpnddemjbmfjja` comes from it.
- **Only with luneod:** the extension does nothing until luneod answers its hello with `active`. No luneod (another
  desktop): Chrome keeps its tab strip. `desktop.browser_apps = false`: the single windows go back into one with tabs.
- **Updates:** luneod compares the version in the hello with its own and sends `update`; the extension asks Chrome to
  check. Chrome loads it ~2 s later, but while it runs without a window only after the first page was open.
- **Older copies loaded by hand** have ids of their own: luneod gives their folder a last version that uninstalls
  itself. A copy with the *same* id (the developer's) must be removed in chrome://extensions first: a policy that
  arrives while it runs leaves the extension broken until Chrome restarts.
- **Theme colours** (`[theme] browser`, `browser/theme.rs`): luneod sends `theme` with a style sheet; the extension
  puts it into every frame (`scripting.insertCSS`, origin USER, so the page's own rules win) and swaps it on a theme
  change. `BrowserThemeColor` changes the new tab page and the frame only, not Chrome's settings pages; the accent
  as its seed gives a glaring light page in dark mode, hence the background.
- Chrome refuses to debug a policy-installed extension (CDP: HTTP 403).

## Links through luneo
- Measured in the guest (2026-12-21, local page, from the request to the page on screen, Chrome
  running): the launcher (Enter on an address; luneod → extension) ~65 ms; `google-chrome-stable
  URL` ~145 ms (about 85 ms of it the new process and Chrome's singleton hand-over); `xdg-open URL`
  adds ~35 ms for its own script. Chrome not running: ~355 ms.
- With Setup → Default apps → "Open links through luneo" (`desktop.fast_links`, default on) and
  Chrome or Chromium as the `text/html` browser, luneod writes a hidden
  `~/.local/share/applications/luneo-links.desktop` (`luneo url %u`) and makes it the default of
  `x-scheme-handler/http` and `https` in `~/.config/mimeapps.list`. `text/html` and the Setup row
  keep the browser. Links from other apps then take ~93 ms (`luneo url`) or ~127 ms (`xdg-open`)
  instead of ~180 ms. Off, or another browser chosen: the two schemes go back to the `text/html`
  app. `luneo uninstall` does the same and removes the desktop file.
- `luneo url` asks luneod (`browser.open`: the extension, else luneod starts the browser); without
  luneod it starts Chrome itself. luneo's own links (chats, notifications, Setup, Tailscale) go to
  the extension directly when it is connected.
- The extension counts as connected while one of its Native Messaging hosts' IPC connections is
  open (before 2026-12-21 it stayed "connected" after Chrome ended, so `browser.open` sent into the
  void).
