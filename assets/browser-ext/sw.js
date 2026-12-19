// luneo's browser extension (B-199 step 4): every tab becomes a window of its own without
// Chrome's tab strip and toolbar ("popup" windows); luneod shows each as an app and drives it
// through Native Messaging (`luneo` relays to luneod's socket). Tabs born from a tab (a link in
// a new tab, window.open) stay with their opener: luneod lays them over it and closes them with it.

const HOST = "dev.luneo.browser";
let port = null;
let retry = 1000;
// Tabs moved out of a tabbed window right now (their window is being made).
const moving = new Set();
// The tab each tab was born from (Chrome forgets it when a tab moves to another window).
const openers = new Map();
// Windows this extension made for a tab (window.open with a size makes its own popup window).
const made = new Set();
// The size a tab born from a tab wants over its opener.
const sizes = new Map();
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
  if (!port) return;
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
  };
}

// A tab in a tabbed window gets a window of its own. A tab born from another tab keeps its opener.
async function popOut(t, focused, settle) {
  if (moving.has(t.id)) return;
  moving.add(t.id);
  try {
    if (settle) {
      await new Promise((r) => setTimeout(r, SETTLE_MS));
      t = await chrome.tabs.get(t.id);
      const w = await chrome.windows.get(t.windowId);
      if (w.type !== "normal") return;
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

async function snapshot() {
  const tabs = await chrome.tabs.query({});
  send({ type: "tabs", tabs: tabs.map(info) });
}

chrome.tabs.onCreated.addListener(async (t) => {
  try {
    const w = await chrome.windows.get(t.windowId);
    if (w.type === "normal") popOut(t, true, true);
  } catch (_) {}
  send({ type: "tab", ...info(t) });
});

chrome.tabs.onUpdated.addListener((_id, change, t) => {
  if ("url" in change || "title" in change || "favIconUrl" in change || "status" in change || "audible" in change) {
    send({ type: "tab", ...info(t) });
  }
});

// A link opened in a new tab or window.open: Chrome sets no openerTabId across windows, this
// names the source tab (it may come after onCreated: the tab is reported again).
// luneo lays it over its opener at the size the page asked for (window.open with a size: Chrome
// made a popup window of that size), else at a medium one.
chrome.webNavigation.onCreatedNavigationTarget.addListener(async (d) => {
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

async function onCmd(m) {
  try {
    switch (m.cmd) {
      case "open": {
        const w = await chrome.windows.create({ url: m.url, type: "popup", focused: true });
        send({ type: "window", window: w.id, tab: w.tabs?.[0]?.id ?? null, opener: null });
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
      case "reload-extension":
        // luneod wrote a newer version of this extension: load it (the tabs stay).
        chrome.runtime.reload();
        return;
    }
    if (m.id != null) send({ type: "done", id: m.id });
  } catch (e) {
    send({ type: "error", id: m.id ?? null, where: m.cmd, message: String(e) });
  }
}

function connect() {
  port = chrome.runtime.connectNative(HOST);
  port.onMessage.addListener(onCmd);
  port.onDisconnect.addListener(() => {
    port = null;
    setTimeout(connect, retry);
    retry = Math.min(retry * 2, 30000);
  });
  send({ type: "hello", id: chrome.runtime.id, version: chrome.runtime.getManifest().version });
  retry = 1000;
  sweep().then(snapshot);
}

chrome.runtime.onStartup.addListener(() => {});
connect();
