// luneo's browser extension (B-199 step 4): every tab becomes a window of its own without
// Chrome's tab strip and toolbar ("popup" windows); luneod shows each as an app and drives it
// through Native Messaging (`luneo` relays to luneod's socket). Tabs born from a tab (a link in
// a new tab, window.open) stay with their opener: luneod lays them over it and closes them with it.

const HOST = "dev.luneo.browser";
let port = null;
let retry = 1000;
// luneod runs and wants tabs as apps (its "active" command). Until then, and in every other desktop,
// the extension does nothing: Chrome keeps its tab strip, nothing is sent.
let active = false;
// Tabs moved out of a tabbed window right now (their window is being made).
const moving = new Set();
// The tab each tab was born from (Chrome forgets it when a tab moves to another window).
const openers = new Map();
// Windows this extension made for a tab (window.open with a size makes its own popup window).
const made = new Set();
// The size a tab born from a tab wants over its opener.
const sizes = new Map();
// Tabs born from a tab that become tabs of its app in luneo (B-217): a link in a new tab, Ctrl+T.
// The rest (window.open at a size of the page's) lie over the app.
const tabbed = new Set();
// Of those: opened in the background (middle click), and the ones that go to the end (Ctrl+T).
const background = new Set();
const appended = new Set();
// A new tab waits this long before it moves out: another extension that made it may put it in a
// tab group first (Claude in Chrome groups the tabs it drives). Tab groups exist in tabbed windows
// only, so a grouped tab and every tab of a window with a group stay where they are.
const SETTLE_MS = 400;

// A window with a tab group belongs to whoever groups there: luneo leaves it as it is.
async function grouped(windowId) {
  try {
    const tabs = await chrome.tabs.query({ windowId });
    return tabs.some((t) => t.groupId !== undefined && t.groupId !== -1);
  } catch (_) {
    return false;
  }
}

function send(msg) {
  if (!port || (!active && msg.type !== "hello")) return;
  try {
    port.postMessage(msg);
  } catch (_) {
    port = null;
  }
}

function info(t) {
  return {
    tab: t.id,
    window: t.windowId,
    url: t.pendingUrl || t.url || "",
    title: t.title || "",
    favicon: t.favIconUrl || "",
    loading: t.status === "loading",
    // Told together with its size (onCreatedNavigationTarget): luneo lays it over its opener then.
    opener: openers.get(t.id) ?? null,
    size: sizes.get(t.id) ?? null,
    audible: !!t.audible,
    tabbed: tabbed.has(t.id),
    background: background.has(t.id),
    append: appended.has(t.id),
  };
}

// A tab in a tabbed window gets a window of its own. A tab born from another tab keeps its opener.
async function popOut(t, focused, settle) {
  if (!active || moving.has(t.id)) return;
  moving.add(t.id);
  try {
    if (settle) {
      await new Promise((r) => setTimeout(r, SETTLE_MS));
      t = await chrome.tabs.get(t.id);
      const w = await chrome.windows.get(t.windowId);
      if (w.type !== "normal" || !active) return;
    }
    if ((t.groupId !== undefined && t.groupId !== -1) || (await grouped(t.windowId))) return;
    const w = await chrome.windows.create({ tabId: t.id, type: "popup", focused });
    made.add(w.id);
    send({ type: "window", window: w.id, tab: t.id, opener: openers.get(t.id) ?? null });
  } catch (e) {
    send({ type: "error", where: "popOut", message: String(e) });
  } finally {
    moving.delete(t.id);
  }
}

async function sweep() {
  const wins = await chrome.windows.getAll({ populate: true });
  for (const w of wins) {
    if (w.type !== "normal") continue;
    if ((w.tabs || []).some((t) => t.groupId !== undefined && t.groupId !== -1)) continue;
    for (const t of w.tabs || []) await popOut(t, true, false);
  }
}

// Turned off in luneo's Setup: the windows of single tabs go back into one with a tab strip.
async function putBack() {
  let home = null;
  for (const w of await chrome.windows.getAll({ populate: true })) {
    if (w.type !== "popup") continue;
    for (const t of w.tabs || []) {
      try {
        if (home === null) home = (await chrome.windows.create({ tabId: t.id, type: "normal", focused: true })).id;
        else await chrome.tabs.move(t.id, { windowId: home, index: -1 });
      } catch (_) {}
    }
  }
}

// luneod's word on whether tabs are apps (after every hello, and when the setting changes).
async function setActive(on) {
  retry = 1000;
  if (on === active) return;
  active = on;
  if (!on) return putBack();
  await sweep();
  await snapshot();
  await sendBookmarks();
  await sendHistory();
  iconsSent.clear();
  for (const t of await chrome.tabs.query({})) sendIcon(t.url || "", t.favIconUrl);
  const ds = await chrome.downloads.search({ orderBy: ["-startTime"], limit: 10 });
  for (const d of ds) send(download(d));
}

// Bookmarks and history for luneo's search (SPEC C6): luneod keeps a copy and searches it itself.
const HISTORY_DAYS = 90;
const HISTORY_MAX = 3000;

// luneod reads a message as one line of at most 64 KiB: long lists go in parts (the first one
// says `reset`, the last one `done`).
const PART_BYTES = 48 * 1024;
function sendList(type, items) {
  let part = [];
  let size = 0;
  let first = true;
  const flush = (done) => {
    send({ type, items: part, reset: first, done });
    first = false;
    part = [];
    size = 0;
  };
  for (const it of items) {
    const n = JSON.stringify(it).length;
    if (n > PART_BYTES / 2) continue;
    if (size + n > PART_BYTES) flush(false);
    part.push(it);
    size += n + 1;
  }
  flush(true);
}

async function sendBookmarks() {
  const out = [];
  const walk = (n, folder) => {
    if (n.url) out.push({ id: n.id, url: n.url, title: n.title || "", folder });
    for (const k of n.children || []) walk(k, n.url ? folder : n.title || folder);
  };
  try {
    for (const root of await chrome.bookmarks.getTree()) walk(root, "");
  } catch (_) {}
  sendList("bookmarks", out);
}

let bookmarksDue = null;
function bookmarksChanged() {
  clearTimeout(bookmarksDue);
  bookmarksDue = setTimeout(sendBookmarks, 300);
}
for (const ev of ["onCreated", "onRemoved", "onChanged", "onMoved", "onImportEnded"]) {
  chrome.bookmarks[ev]?.addListener(bookmarksChanged);
}

async function sendHistory() {
  try {
    const items = await chrome.history.search({ text: "", startTime: Date.now() - HISTORY_DAYS * 864e5, maxResults: HISTORY_MAX });
    sendList("history", items.map((h) => ({ url: h.url, title: h.title || "", visits: h.visitCount || 0, last: Math.round(h.lastVisitTime || 0) })));
  } catch (_) {}
}

chrome.history.onVisited.addListener((h) => {
  if ((h.url || "").length > PART_BYTES / 2) return;
  send({ type: "visit", url: h.url, title: h.title || "", visits: h.visitCount || 0, last: Math.round(h.lastVisitTime || Date.now()) });
});
chrome.history.onVisitRemoved.addListener(() => sendHistory());

// Downloads for luneo's status line.
function download(d) {
  return {
    type: "download",
    id: d.id,
    file: d.filename || "",
    url: d.finalUrl || d.url || "",
    state: d.state || "in_progress",
    received: d.bytesReceived || 0,
    total: d.totalBytes || 0,
    paused: !!d.paused,
    error: d.error || "",
  };
}
chrome.downloads.onCreated.addListener((d) => send(download(d)));
chrome.downloads.onChanged.addListener(async (c) => {
  try {
    const [d] = await chrome.downloads.search({ id: c.id });
    if (d) send(download(d));
  } catch (_) {}
});
chrome.downloads.onErased.addListener((id) => send({ type: "download-gone", id }));

// A site's icon (Chrome's favicon cache) as a PNG in base64: once the tab has a favicon of its
// own (none: Chrome's globe), again when it changes.
const iconsSent = new Map();
async function sendIcon(pageUrl, favicon) {
  if (!favicon) return;
  let host;
  try {
    const u = new URL(pageUrl);
    if (!/^https?:$/.test(u.protocol)) return;
    host = u.hostname;
  } catch (_) {
    return;
  }
  if (iconsSent.get(host) === favicon) return;
  iconsSent.set(host, favicon);
  try {
    const r = await fetch(chrome.runtime.getURL("_favicon/?pageUrl=" + encodeURIComponent(pageUrl) + "&size=64"));
    const b = new Uint8Array(await r.arrayBuffer());
    let s = "";
    for (let i = 0; i < b.length; i++) s += String.fromCharCode(b[i]);
    const png = btoa(s);
    if (png.length < PART_BYTES) send({ type: "icon", host, png });
  } catch (e) {
    iconsSent.delete(host);
  }
}

async function snapshot() {
  const tabs = await chrome.tabs.query({});
  send({ type: "tabs", tabs: tabs.map(info) });
}

chrome.tabs.onCreated.addListener(async (t) => {
  try {
    const w = await chrome.windows.get(t.windowId);
    // A tab opened in the background (middle click) doesn't take the focus.
    if (w.type === "normal" && t.active === false && t.openerTabId !== undefined) background.add(t.id);
    if (w.type === "normal") popOut(t, !background.has(t.id), true);
  } catch (_) {}
  send({ type: "tab", ...info(t) });
});

chrome.tabs.onUpdated.addListener((_id, change, t) => {
  if ("favIconUrl" in change || change.status === "complete") sendIcon(t.url || "", t.favIconUrl);
  if ("url" in change || "title" in change || "favIconUrl" in change || "status" in change || "audible" in change) {
    send({ type: "tab", ...info(t) });
  }
});

// A link opened in a new tab or window.open: Chrome sets no openerTabId across windows, this
// names the source tab (it may come after onCreated: the tab is reported again).
// luneo lays it over its opener at the size the page asked for (window.open with a size: Chrome
// made a popup window of that size), else at a medium one.
chrome.webNavigation.onCreatedNavigationTarget.addListener(async (d) => {
  if (!active) return;
  try {
    // A tab in a tabbed window is about to get a window of this extension's (its old window
    // closes on the way).
    let t, w;
    for (let i = 0; i < 40; i++) {
      t = await chrome.tabs.get(d.tabId);
      w = await chrome.windows.get(t.windowId).catch(() => null);
      if (w && w.type !== "normal") break;
      await new Promise((r) => setTimeout(r, 25));
    }
    if (!w) return;
    if (made.has(w.id)) {
      // A link in a new tab: a tab of its opener's app (B-217).
      tabbed.add(t.id);
      const o = await chrome.windows.get((await chrome.tabs.get(d.sourceTabId)).windowId);
      sizes.set(t.id, [Math.round(o.width * 0.72), Math.round(o.height * 0.8)]);
    } else {
      sizes.set(t.id, [w.width, w.height]);
    }
    openers.set(d.tabId, d.sourceTabId);
    send({ type: "tab", ...info(t) });
  } catch (e) {
    send({ type: "error", where: "popup", message: String(e) });
  }
});

chrome.windows.onRemoved.addListener((id) => made.delete(id));

chrome.tabs.onRemoved.addListener((id, r) => {
  openers.delete(id);
  sizes.delete(id);
  tabbed.delete(id);
  background.delete(id);
  appended.delete(id);
  send({ type: "closed", tab: id, window: r.windowId });
});

chrome.tabs.onAttached.addListener(async (id) => {
  try {
    send({ type: "tab", ...info(await chrome.tabs.get(id)) });
  } catch (_) {}
});

// A tabbed window (Chrome's own Ctrl+N, a session restore): its tabs go out at once.
chrome.windows.onCreated.addListener(async (w) => {
  if (w.type !== "normal") return;
  for (const t of await chrome.tabs.query({ windowId: w.id })) popOut(t, true, true);
});

// luneo's colours for websites: a small style sheet from luneod, below the page's own (origin USER).
// Nothing is read from a page. Pages Chrome keeps to itself (chrome://, the Web Store) refuse it.
let themeCss = null;

async function paint(target) {
  if (!themeCss) return;
  try {
    await chrome.scripting.insertCSS({ target, css: themeCss, origin: "USER" });
  } catch (_) {}
}

async function setTheme(css) {
  const old = themeCss;
  if (css === old) return;
  themeCss = css;
  await Promise.all(
    (await chrome.tabs.query({})).map(async (t) => {
      const target = { tabId: t.id, allFrames: true };
      await paint(target);
      try {
        if (old) await chrome.scripting.removeCSS({ target, css: old, origin: "USER" });
      } catch (_) {}
    }),
  );
}

chrome.webNavigation.onCommitted.addListener((d) => paint({ tabId: d.tabId, frameIds: [d.frameId] }));

async function onCmd(m) {
  try {
    switch (m.cmd) {
      case "theme":
        await setTheme(m.css || null);
        break;
      case "active":
        await setActive(!!m.on);
        break;
      case "open": {
        const w = await chrome.windows.create({ url: m.url, type: "popup", focused: true });
        const tab = w.tabs?.[0]?.id ?? null;
        made.add(w.id);
        // Ctrl+T in an app (B-217): a tab at the end of its tabs.
        if (m.opener != null && tab != null) {
          openers.set(tab, m.opener);
          tabbed.add(tab);
          appended.add(tab);
        }
        send({ type: "window", window: w.id, tab, opener: m.opener ?? null });
        if (tab != null) send({ type: "tab", ...info(await chrome.tabs.get(tab)) });
        break;
      }
      case "navigate":
        await chrome.tabs.update(m.tab, { url: m.url });
        break;
      case "back":
        await chrome.tabs.goBack(m.tab);
        break;
      case "forward":
        await chrome.tabs.goForward(m.tab);
        break;
      case "reload":
        await chrome.tabs.reload(m.tab);
        break;
      case "close":
        await chrome.tabs.remove(m.tab);
        break;
      case "sync":
        await sweep();
        await snapshot();
        break;
      case "bookmark": {
        // The star: a page not bookmarked yet goes into "Other bookmarks", a bookmarked one leaves.
        const found = await chrome.bookmarks.search({ url: m.url });
        if (found.length) {
          for (const b of found) await chrome.bookmarks.remove(b.id);
        } else {
          await chrome.bookmarks.create({ url: m.url, title: m.title || m.url });
        }
        break;
      }
      case "show-download":
        chrome.downloads.show(m.download);
        break;
      case "cancel-download":
        await chrome.downloads.cancel(m.download);
        break;
      case "clear-history":
        // Setup → Privacy (B-201): the whole browsing history; bookmarks stay.
        await chrome.history.deleteAll();
        await sendHistory();
        break;
      case "update":
        // A newer version lies where the policy points (onUpdateAvailable loads it, the tabs stay).
        await lookForUpdate();
        break;
    }
    if (m.id != null) send({ type: "done", id: m.id });
  } catch (e) {
    send({ type: "error", id: m.id ?? null, where: m.cmd, message: String(e) });
  }
}

// One check is enough: Chrome loads the new version once a page was open (it puts background work off
// while it runs without a window), then onUpdateAvailable. Too many checks are "throttled": later then.
async function lookForUpdate() {
  const r = await chrome.runtime.requestUpdateCheck();
  send({ type: "update", ...r });
  if (r.status === "throttled") setTimeout(lookForUpdate, 10 * 60 * 1000);
}

function connect() {
  port = chrome.runtime.connectNative(HOST);
  port.onMessage.addListener(onCmd);
  port.onDisconnect.addListener(() => {
    // No luneod (it restarts, or this is another desktop). Windows stay as they are.
    port = null;
    active = false;
    setTimeout(connect, retry);
    retry = Math.min(retry * 2, 30000);
  });
  send({ type: "hello", id: chrome.runtime.id, version: chrome.runtime.getManifest().version });
}

chrome.runtime.onUpdateAvailable.addListener((d) => {
  send({ type: "update", status: "loading", version: d.version });
  chrome.runtime.reload();
});
chrome.runtime.onStartup.addListener(() => {});
connect();
