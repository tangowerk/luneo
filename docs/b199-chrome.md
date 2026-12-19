# B-199 step 4: Chrome as luneo's page engine

Every browser tab is an app of its own in luneo: no tab strip, no toolbar. Chrome draws the
page, luneo is everything around it. Step 4a (this document) builds the bridge; the browser
controls in the status line, the keys and the force-install policy follow in 4b.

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
  - At start it writes the extension to `$XDG_DATA_HOME/luneo/browser-ext`. The manifest gets
    this user's key, made once with openssl, which gives a stable id.
  - It writes the host manifests to `~/.config/{google-chrome,chromium}/NativeMessagingHosts/dev.luneo.browser.json`.
    A guest desktop writes them into its own data folder instead.
  - It pairs Chrome windows with luneo-wm windows: the app id is `chrome-<extension id>-<profile>`,
    the title is matched first, then the order the windows came in.
  - In the list, a browser app is shown by its site, with the page title below. Its place
    key is `web:<host>`.

## Tabs born from a tab
- A link opened in a new tab and `window.open` lie over the app they came from (luneo_wm_v1
  v30 `set_parent`: a dialog of that window). They don't appear in the list, show and hide
  with their app, and close with it.
- Size:
  - `window.open` with a size gets that size;
  - a link in a new tab gets a medium size (72 % × 80 % of its app).
- Chrome sets no `openerTabId` across windows. The extension takes the source from
  `webNavigation.onCreatedNavigationTarget` and reports it together with the size.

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
  `--disable-features=DisableLoadExtensionCommandLineSwitch`. Google Chrome will get the
  extension through policy in 4b.
