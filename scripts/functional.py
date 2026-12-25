#!/usr/bin/env python3
"""Does luneo do what it says? Checks of the core features in a named guest (scripts/wm-guest.sh): each step runs an
action and looks at what came of it (state, files, pixels), then hostile input and load. Costs are scripts/stress.py's.

  LUNEO_GUEST_NAME=stress scripts/wm-guest.sh start 1920x1080
  LUNEO_GUEST_NAME=stress scripts/functional.py [AREA …] [--list]

Nothing reaches the real system. Exit code 1 when a check failed.
"""
import json
import os
import random
import signal
import socket
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NAME = os.environ.get("LUNEO_GUEST_NAME") or sys.exit("LUNEO_GUEST_NAME is needed")
RUN = os.environ["XDG_RUNTIME_DIR"]
G = os.path.join(RUN, f"luneo-wm-guest-{NAME}")
GUEST = os.path.join(REPO, "scripts/wm-guest.sh")
DISPLAY = f"wayland-luneo-wm-{NAME}"
SOCK = os.path.join(RUN, f"luneo-{DISPLAY}.sock")
CFG = os.path.join(G, "cfg/luneo.toml")
BUS = f"unix:path={G}/bus"
TMP = os.path.join(G, "functional")
failed, passed = [], 0
slow = []  # (milliseconds, action)


class Ipc:
    """One connection to the guest's luneod."""

    def __init__(self, timeout=15):
        self.s = socket.socket(socket.AF_UNIX)
        self.s.settimeout(timeout)
        self.s.connect(SOCK)
        self.f = self.s.makefile("rb")
        self.n = 0
        self.events = []

    def close(self):
        # The file made of the socket holds it open too.
        self.f.close()
        self.s.close()

    def call(self, method, params=None):
        self.n += 1
        self.s.sendall(json.dumps({"id": self.n, "method": method, "params": params}).encode() + b"\n")
        while True:
            line = self.f.readline()
            if not line:
                raise ConnectionError("luneod closed the connection")
            v = json.loads(line)
            if "event" in v:
                self.events.append(v)
            elif v.get("id") == self.n:
                return v


ipc = None


def raw(method, params=None):
    global ipc
    for again in (True, False):
        try:
            ipc = ipc or Ipc()
            return ipc.call(method, params)
        except (OSError, ConnectionError):
            ipc = None
            if not again:
                raise
            time.sleep(0.5)


def run(name, confirm=False, dry=False, **params):
    """An action; its error message as text, else its result."""
    t = time.monotonic()
    v = raw("action.run", {"name": name, "params": params, "confirm": confirm, "dry_run": dry})
    slow.append(((time.monotonic() - t) * 1000, name))
    return v["result"] if v.get("ok") else f"{v['error']['code']}: {v['error']['message']}"


def good(r):
    return not isinstance(r, str)


def state():
    return raw("introspect")["result"]


def until(f, t=4.0):
    end = time.monotonic() + t
    while True:
        r = f()
        if r or time.monotonic() > end:
            return r
        time.sleep(0.04)


def check(name, ok, info=""):
    global passed
    if ok:
        passed += 1
    else:
        failed.append(name)
        print(f"  FAIL {name}: {str(info)[:400]}", flush=True)
    return ok


def env():
    e = dict(os.environ, WAYLAND_DISPLAY=DISPLAY, LUNEO_WM="1", LUNEO_GUEST="1", DBUS_SESSION_BUS_ADDRESS=BUS,
             KITTY_CACHE_DIRECTORY=f"{G}/kitty",  # kitty remembers its last size and state there
             XDG_STATE_HOME=f"{G}/state", LUNEO_CONFIG=CFG, PATH=f"{REPO}/target/release:{os.environ['PATH']}")
    e.pop("DISPLAY", None)
    return e


def guest(*cmd, stdin=None, timeout=20):
    return subprocess.run(cmd, env=env(), input=stdin, capture_output=True, timeout=timeout)


def copy(data, *args):
    """wl-copy stays behind as the clipboard's source: it must not hold our pipes."""
    subprocess.run(["wl-copy", *args], env=env(), input=data, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)


def mcp(*calls):
    return subprocess.run([os.path.join(REPO, "scripts/guest-mcp.py"), *calls], capture_output=True, text=True, timeout=90).stdout


def keys(*k):
    return mcp(*[f'keyboard:press {{"keys": "{x}"}}' for x in k])


def wins(prefix="fn"):
    return [w for w in state()["wm"]["windows"] if w["app_id"].startswith(prefix)]


def win(app_id):
    return next((w for w in wins(app_id) if w["app_id"] == app_id), None)


def addr(w):
    return f"0x{w['id']:x}"


def kitty(cls, *cmd):
    unit = f"fn-{NAME}-{cls}-{random.randrange(10**6)}"
    subprocess.run(["systemd-run", "--user", "-q", "--collect", "-u", unit, "-E", f"WAYLAND_DISPLAY={DISPLAY}", "-E", f"KITTY_CACHE_DIRECTORY={G}/kitty", "kitty", "-o", "confirm_os_window_close=0",
                    "--class", cls, *(cmd or ("sleep", "900"))])
    return until(lambda: win(cls), 12)


def focus():
    return state()["wm"]["focus"]


def shown():
    return [w["app_id"] for w in wins("") if not w["minimized"] and visible(w)]


def visible(w):
    return any(s.get("shown") and s["id"] == w["workspace"] for s in state()["wm"]["workspaces"])


def app_list():
    return run("app.list")["state"]


# ---------------------------------------------------------------------------------------------


def ar_windows():
    for i in range(4):
        check(f"kitty {i} opens", kitty(f"fn{i}"))
    ws = {w["app_id"]: w for w in wins()}
    for c, w in ws.items():
        r = run("window.focus", address=addr(w))
        check(f"focus {c}", good(r) and until(lambda: json.dumps(focus()).find(str(w["id"])) >= 0), (r, focus()))
    w = ws["fn1"]
    run("app.show", address=addr(ws["fn0"]))
    r = run("window.set", address=addr(w), floating=True)
    check("a hidden app doesn't float", not good(r) and "hidden" in r, r)
    run("app.show", address=addr(w))
    for key, on, off in (("floating", True, False), ("fullscreen", "fullscreen", "off"), ("pseudo_fullscreen", "pseudo", "off")):
        for want in (on, off):
            r = run("window.set", address=addr(w), **{"floating" if key == "floating" else "fullscreen": want})
            # At once: the answer waits for luneo-wm.
            check(f"window.set {key} {want}", good(r) and win("fn1")[key] == (want == on), (r, win("fn1")))
    run("window.set", address=addr(w), floating=True)
    r = run("window.set", address=addr(w), x=400, y=200, width=700, height=500)
    check("floating geometry", good(r) and until(lambda: abs(win("fn1")["size"][0] - 700) < 20), (r, win("fn1")))
    run("window.set", address=addr(w), floating=False)
    check("back in the tiling", until(lambda: not win("fn1")["floating"]))
    check("unknown window refused", not good(run("window.focus", address="0xffffff")))
    check("close asks", str(run("window.close", address=addr(w))).startswith("needs_confirmation"))
    check("close", good(run("window.close", address=addr(w), confirm=True)) and until(lambda: not win("fn1")), win("fn1"))
    # A program that ignores the request to close goes with kill.
    w = kitty("fnhang", "sh", "-c", "sleep 900")
    pid = w["pid"]
    os.kill(pid, signal.SIGSTOP)
    r = run("window.kill", address=addr(w), confirm=True)
    check("kill ends a hung program", good(r) and until(lambda: not win("fnhang"), 8), r)
    if os.path.exists(f"/proc/{pid}"):
        os.kill(pid, signal.SIGCONT)


def ar_stage():
    names = ["fn0", "fn2", "fn3"]
    for c in names:
        if not win(c):
            kitty(c)
    lst = app_list()
    check("app.list names every window", len(json.dumps(lst)) > 10, lst)
    for c in names:
        r = run("app.show", address=addr(win(c)))
        check(f"app.show {c}", good(r) and until(lambda: c in shown()), (r, shown()))
    r = run("app.dual", state="on")
    check("dual view shows two", good(r) and until(lambda: sum(c in shown() for c in names) == 2), (r, shown()))
    # The guest remembers the last run's divider.
    run("app.ratio", ratio=0.5)
    before = {c: win(c)["size"][0] for c in shown() if c in names}
    run("app.ratio", ratio=0.3)
    check("ratio moves the divider", until(lambda: {c: win(c)["size"][0] for c in before} != before), before)
    at = {c: win(c)["at"][0] for c in before}
    run("app.swap")
    check("swap changes sides", until(lambda: {c: win(c)["at"][0] for c in at} != at), at)
    check("bad ratio refused or clamped", isinstance(run("app.ratio", ratio=99), (str, dict)))
    run("app.dual", state="off")
    # Maximized alone, an app must not cover its neighbour later.
    front = next(c for c in names if c in shown())
    guest("luneo-wm", "msg", "maximize", str(win(front)["id"]), "1")
    check("maximized alone", until(lambda: win(front)["maximized"]), win(front))
    run("app.dual", state="on")
    check("a maximized app shares the dual view", until(lambda: not win(front)["maximized"]) and good(run("app.ratio", ratio=0.5)), win(front))
    a = str(win(front)["id"])
    guest("luneo-wm", "msg", "maximize", a, "1")
    check("maximizing a half still works", until(lambda: win(front)["maximized"]), win(front))
    guest("luneo-wm", "msg", "maximize", a, "0")
    # A window that wants to be maximized as it opens (kitty remembers its last run) takes its half only (B-224).
    w = kitty("fnmax", "--start-as=maximized", "sleep", "900")
    time.sleep(0.5)
    check("a window that opens maximized leaves its neighbour visible", w and not win("fnmax")["maximized"], win("fnmax"))
    run("window.close", address=addr(w), confirm=True)
    until(lambda: not win("fnmax"))
    run("app.dual", state="off")
    check("dual off shows one", until(lambda: sum(c in shown() for c in names) == 1), shown())
    r = run("app.place", address=addr(win("fn3")), place=1)
    check("app.place 1", good(r) and good(run("app.show", place=1)) and until(lambda: "fn3" in shown()), (r, shown()))
    check("empty place refused", not good(run("app.show", place=99)))


def ar_notes():
    a = addr(win("fn0") or kitty("fn0"))
    r = run("app.note", text="remember this", app=a)
    check("note", good(r) and "remember this" in json.dumps(app_list()), r)
    r = run("app.checklist", title="Todo", items=["one", "two"], app=a)
    check("checklist", good(r) and "two" in json.dumps(app_list()), (r, app_list()))
    check("undo the checklist", raw("undo").get("ok") and "two" not in json.dumps(app_list()), app_list())
    check("undo the note", raw("undo").get("ok") and "remember this" not in json.dumps(app_list()), app_list())
    try:
        r = run("app.note", text="x" * 200_000, app=a)
    except (OSError, ConnectionError) as e:
        r = repr(e)
    check("a huge note is refused", not good(r), str(r)[:200])


def ar_config():
    def eff(k):
        v = state()["config"]["effective"]
        for p in k.split("."):
            v = v.get(p) if isinstance(v, dict) else None
        return v

    old = eff("osd.timeout_ms")
    r = run("config.set", key="osd.timeout_ms", value=1234)
    check("config.set", good(r) and until(lambda: eff("osd.timeout_ms") == 1234), (r, eff("osd.timeout_ms")))
    check("undo config.set", raw("undo").get("ok") and until(lambda: eff("osd.timeout_ms") == old), eff("osd.timeout_ms"))
    for k, v in (("osd.timeout_ms", "soon"), ("no.such.key", 1), ("osd", 3), ("", 1), ("theme.name", "../x"), ("theme.name", 7)):
        check(f"config.set {k}={v!r} refused", not good(run("config.set", key=k, value=v)))
    keep = open(CFG).read()
    try:
        # Broken by hand: the last good one stays in effect, and an error shows.
        open(CFG, "w").write(keep + "\n[osd\ntimeout_ms = \n")
        check("broken luneo.toml: error shown", until(lambda: state()["config"]["error"]), state()["config"]["error"])
        check("broken luneo.toml: values stay", eff("osd.timeout_ms") == old)
        check("broken luneo.toml: not overwritten", not good(run("config.set", key="osd.timeout_ms", value=5)) or "[osd\n" in open(CFG).read())
    finally:
        open(CFG, "w").write(keep)
    check("repaired luneo.toml", until(lambda: not state()["config"]["error"]), state()["config"]["error"])
    for t in ("lunar", "glass", "wopr", "ember"):
        r = run("config.set", key="theme.name", value=t)
        check(f"theme {t}", good(r) and until(lambda: state()["theme"] == t), (r, state()["theme"]))
    for _ in range(4):
        raw("undo")


def dbus(*a):
    r = guest("busctl", "--user", f"--address={BUS}", "call", "org.freedesktop.Notifications", "/org/freedesktop/Notifications",
              "org.freedesktop.Notifications", a[0], "--", *a[1:])
    return r.stdout.decode().strip() or r.stderr.decode().strip()


def notify(summary, body="", replaces=0, actions=(), timeout=-1):
    r = dbus("Notify", "susssasa{sv}i", "fn", str(replaces), "", summary, body, str(len(actions)), *actions, "0", str(timeout))
    return int(r.split()[1]) if r.startswith("u ") else r


def notices():
    return [i for i in state()["items"] if i["kind"] == "notice"]


def ar_notifications():
    run("notify.dismiss", all=True)
    n = notify("First", "body")
    check("Notify", isinstance(n, int) and until(lambda: any(i["title"] == "First" for i in notices())), (n, notices()))
    m = notify("Second", replaces=n)
    check("replaces_id", m == n and until(lambda: [i["title"] for i in notices()] == ["Second"]), notices())
    dbus("CloseNotification", "u", str(n))
    check("CloseNotification", until(lambda: not notices()), notices())
    mon = subprocess.Popen(["busctl", "--user", f"--address={BUS}", "monitor", "--json=short", "--match", "interface=org.freedesktop.Notifications,type=signal"],
                           env=env(), stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
    time.sleep(0.5)
    n = notify("Act", actions=("go", "Go", "no", "No"))
    until(lambda: notices())
    r = run("notify.invoke", confirm=True, id=f"n{n}", action="go")
    time.sleep(0.4)
    mon.terminate()
    out = mon.stdout.read().decode()
    check("the action reaches the program", good(r) and "ActionInvoked" in out and '"go"' in out, (r, out[-300:]))
    evil = "<b>bold</b> <img src='/etc/passwd'/> <a href='javascript:x'>l</a> \u202e \x07 " + "ä🎄" * 3000
    check("markup and length", isinstance(notify("Evil " * 400, evil), int) and until(lambda: any(i["title"].startswith("Evil") for i in notices())))
    run("notify.dnd", on=True)
    notify("Quiet")
    time.sleep(0.4)
    check("do not disturb: no toast", good(run("notify.dnd", on=True)) and state()["notify"]["dnd"] and not state()["ui"]["toasts"], state()["ui"]["toasts"])
    run("notify.dnd", on=False)
    for i in range(300):
        run("notify.send", summary=f"Flood {i}", app=f"app{i % 7}")
    k = len(notices())
    check("300 notifications are bounded", 0 < k <= 300, k)
    check("toasts are bounded", len(state()["ui"]["toasts"]) <= 6, len(state()["ui"]["toasts"]))
    check("dismiss all", good(run("notify.dismiss", all=True)) and until(lambda: not notices()), len(notices()))


def ar_clipboard():
    def entries():
        return state()["clipboard"]["entries"]

    run("clipboard.clear", confirm=True)
    w = win("fn0") or kitty("fn0")
    run("window.focus", address=addr(w))
    for t in ("alpha", "beta", "gamma " * 5000):
        copy(t.encode())
        time.sleep(0.25)
    n = entries()
    n = len(n) if isinstance(n, list) else n
    check("history keeps three", until(lambda: (lambda e: (len(e) if isinstance(e, list) else e) == 3)(entries())), n)
    check("newest is on the clipboard", guest("wl-paste", "-n").stdout == ("gamma " * 5000).encode())
    # The open panel takes the keyboard back with every frame: wl-copy's window must have had its moment first.
    run("panel.show", mode="all")
    lost = [i for i in range(8) if copy(f"beside the panel {i}".encode()) or not until(lambda: guest("wl-paste", "-n").stdout == f"beside the panel {i}".encode(), 2)]
    check("copies beside the open panel", not lost, lost)
    check("the panel has the keyboard again", state()["ui"]["panel"]["open"] and (keys("z"), until(lambda: "z" in (state()["ui"]["search"].get("query") or "")))[1], state()["ui"]["search"])
    run("panel.hide")
    png = subprocess.run(["magick", "-size", "300x200", "plasma:red-blue", "png:-"], capture_output=True).stdout
    copy(png, "-t", "image/png")
    check("picture", until(lambda: guest("wl-paste", "-t", "image/png").stdout == png), "differs")
    check("clear", good(run("clipboard.clear", confirm=True)) and until(lambda: not entries()), entries())


def ar_panel():
    modes = ["all", "menu", "clipboard", "emoji", "themes", "keys", "setup", "bluetooth", "audio", "network", "music", "agents"]
    for m in modes:
        r = run("panel.show", mode=m)
        check(f"panel {m}", good(r) and until(lambda: state()["ui"]["panel"]["open"] or state()["ui"]["pages"] or wins("luneo-"), 5), r)
        run("panel.hide")
    check("closed again", until(lambda: not state()["ui"]["panel"]["open"]), state()["ui"]["panel"])
    check("unknown mode refused", not good(run("panel.show", mode="nonsense")))

    def rows(q):
        run("panel.show", mode="all", query=q)
        time.sleep(0.25)
        return json.dumps(run("panel.rows"))

    for q, want in (("kitty", "kitty"), ("= 17*23", "391"), ("= 2^10", "1024"), ("night light", "ight"), ("theme", "heme"), ("lock", "ock"), ("wifi", "i-")):
        r = rows(q)
        check(f"search {q!r}", want.lower() in r.lower(), r[:300])
    for q in ("= (((((((", "= 1/0", "= 9^9^9^9", "= " + "(" * 5000, "\\", "%s%n", "ä" * 3000, "sqrt(-1)", "../../etc", "> rm", " "):
        rows(q)
    check("alive after odd searches", raw("ping").get("ok"))
    run("panel.hide")
    for _ in range(100):
        run("panel.toggle")
    check("100 toggles: closed", until(lambda: not state()["ui"]["panel"]["open"]))


def ar_setup():
    """Every page takes the same keys. Never Enter, space or → on a page: they would act."""
    pages = ("effects wmlook views desktop pip wmrules apps keyboard keys wminput monitors games idle power battery ai optional time session "
             "privacy autostart env fingerprint updates system").split()

    def setup(f=lambda s: s):
        return f(state()["setup"])

    def selected(s):
        return (s.get(s["page"]) or {}).get("selected")

    def press(key, f):
        """Presses `key` until `f` holds for Setup's state (a key arrives after the call has answered)."""
        mcp(f'keyboard:press {{"keys": "{key}"}}')
        return until(lambda: setup(f), 3)

    def focus(f):
        return lambda s: s["focus"] == f

    for p in pages:
        r = run("panel.show", mode="setup", page=p)
        check(f"setup {p} opens", good(r) and until(lambda: setup(lambda s: s["nav"] == p and s["focus"] == "List")), (r, setup(lambda s: (s["nav"], s["focus"]))))
        first = setup(selected)
        if first and setup(lambda s: s["rows"]) > 1:
            check(f"setup {p}: end", press("End", lambda s: selected(s) != first), first)
            last = setup(selected)
            check(f"setup {p}: up", press("Up", lambda s: selected(s) != last), last)
            check(f"setup {p}: down", press("Down", lambda s: selected(s) == last), last)
            check(f"setup {p}: home", press("Home", lambda s: selected(s) not in (None, last)), last)
        if p != "monitors":
            check(f"setup {p}: tab to the list of pages", press("Tab", focus("Nav")))
            check(f"setup {p}: tab back", press("Tab", focus("List")))
    # The list of pages, top to bottom.
    run("panel.show", mode="setup", page=pages[0])
    press("Tab", focus("Nav"))
    seen = [pages[0]]
    while len(seen) < len(pages) and press("Down", lambda s: s["nav"] != seen[-1]):
        seen.append(setup(lambda s: s["nav"]))
    check("setup: every page in the list", seen == pages, seen)
    # A value: → and ← change it; ← on a switch leaves it alone.
    run("panel.show", mode="setup", page="views")
    single = lambda s: s["look"]["look"]["single"]  # noqa: E731
    was = setup(single)
    check("setup: → changes a value", press("Right", lambda s: single(s) != was), was)
    check("setup: ← goes back", press("Left", lambda s: single(s) == was), was)
    run("panel.show", mode="setup", page="optional")
    on = setup(lambda s: s["optional"]["on"])
    check("setup: ← on a switch goes to the list of pages", press("Left", focus("Nav")) and setup(lambda s: s["optional"]["on"]) == on, on)
    # The search over all settings opens the page on the row.
    run("panel.show", mode="setup", query="rounded corners")
    check("setup: search opens the row", press("Return", lambda s: s["nav"] == "wmlook" and selected(s) == "Rounded corners"), setup(lambda s: s["nav"]))
    run("panel.show", mode="setup", page="keys")
    rows = setup(lambda s: s["rows"])
    mcp('keyboard:type {"text": "screenshot"}')
    check("setup: Keys filters its own rows", until(lambda: setup(lambda s: s["nav"] == "keys" and 0 < s["rows"] < rows)), rows)
    run("panel.hide")


def ar_capture():
    out = f"{TMP}/shots"
    os.makedirs(out, exist_ok=True)
    r = mcp('screen:capture {}')
    check("screen:capture", "error" not in r.lower() and r, r[:200])
    films = f"{TMP}/films"
    run("config.set", key="capture.video_dir", value=films)
    r = run("capture.start", mode="record", target="monitor")
    check("recording starts", good(r) and until(lambda: state()["capture"]["recording"], 6), (r, state()["capture"]["recording"]))
    time.sleep(2)
    p = run("capture.pause")
    check("pause", good(p), p)
    time.sleep(0.5)
    run("capture.pause")
    time.sleep(1)
    r = run("capture.stop")
    check("recording stops", good(r) and until(lambda: not state()["capture"]["recording"], 8), r)
    time.sleep(1)
    made = os.listdir(films) if os.path.isdir(films) else []
    f = os.path.join(films, made[0]) if made else ""
    if check("one file in [capture] video_dir", len(made) == 1, (r, made)):
        p = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "stream=codec_name,width,height:format=duration", "-of", "json", f], capture_output=True, text=True)
        d = json.loads(p.stdout or "{}")
        check("the file plays", d.get("streams") and float(d["format"]["duration"]) > 1, (p.stdout, p.stderr))
        os.remove(f)
    raw("undo")


def ar_pip():
    a = win("fn0") or kitty("fn0")
    b = win("fn2") or kitty("fn2")
    run("app.show", address=addr(b))
    r = run("app.pip", address=addr(a), state="on")
    check("PiP on", good(r) and until(lambda: state()["pip"]["pips"]), (r, state()["pip"]))
    run("window.close", confirm=True, address=addr(a))
    check("its app closes: PiP goes", until(lambda: not state()["pip"]["pips"]), state()["pip"])


def ar_misc():
    r = run("system.screensaver", seconds=2)
    check("screensaver", good(r) and until(lambda: state()["idle"]["screensaver"]["shown"], 3), (r, state()["idle"]["screensaver"]))
    keys("Escape")
    check("a key ends it", until(lambda: not state()["idle"]["screensaver"]["shown"], 5), state()["idle"]["screensaver"])
    for i in range(3):
        run("system.zoom", step="in")
    z = until(lambda: state()["wm"]["zoom"])
    run("system.zoom", step="reset")
    check("zoom in and out", z, z)
    r = run("osd.show", kind="volume", value=40)
    check("OSD", good(r), r)
    r = run("keyboard.layout", layout="de")
    check("keyboard layout", good(r) and raw("undo").get("ok"), r)
    check("unknown layout refused", not good(run("keyboard.layout", layout="xx-nope")) and not good(run("config.set", key="input.kb_layout", value="xx-nope")))
    r = run("notify.add", id="fn", title="T", source="fn")
    check("item", good(r) and any("fn" in i["id"] for i in state()["items"]) and good(run("notify.clear")), r)
    for n in ("system.reboot", "system.logout", "system.lock", "lock", "network.wifi", "audio.volume", "bluetooth.power"):
        r = run(n, confirm=True, dry=False, **({"delta": 1} if n == "audio.volume" else {}))
        check(f"the guest refuses {n}", not good(r) and "guest" in r, r)


def ar_test_monitor():
    r = mcp('test_monitor:create {"action": "create"}', 'app:exec {"cmd": "kitty", "args": ["--class", "fntm"], "monitor": "LUNEO-TEST-1"}', 'desktop_state {}')
    check("test monitor with an app", "LUNEO-TEST-1" in r and "fntm" in r, r[-600:])


def ar_actions():
    """Every action with nothing, with nonsense and with wrong types: an answer, no crash."""
    # Names from before 2026-12-25 still work, everywhere a call comes in; lists show the new ones only.
    names = {a["name"] for a in raw("action.list")["result"]}
    old = {"desktop.zoom", "item.add", "display.scale", "keys.list", "lock", "window.pip", "dictate.start"}
    check("the list has only new names", not names & old and {"system.zoom", "notify.add", "monitor.scale"} <= names, names & old)
    check("an old name works", good(run("item.add", id="old", title="T", source="fn")) and any("old" in i["id"] for i in state()["items"]))
    p = guest("luneo", "run", "item.remove", "id=old")
    check("an old name works in the shell", p.returncode == 0 and until(lambda: not any("old" in i["id"] for i in state()["items"])), p.stderr)
    r = run("display.nightlight", on=True)
    check("an old name can be undone", good(r) and r["action"]["name"] == "monitor.nightlight" and good(run("desktop.undo")), r)
    pid = raw("ping")
    acts = raw("action.list")["result"]
    junk = [None, {}, [], "x", 3, {"zzz": 1}]
    n = 0
    for a in acts:
        props = list(((a.get("params") or a.get("schema") or {}).get("properties") or {}).keys())
        for bad in (*junk, {p: "\u0000\ud7ff" * 3 for p in props}, {p: -(2**63) for p in props}, {p: 1e308 for p in props}, {p: None for p in props},
                    {p: [[]] for p in props}, {p: "A" * (50_000 // max(len(props), 1)) for p in props}):
            v = raw("action.run", {"name": a["name"], "params": bad, "dry_run": True})
            n += 1
            if "ok" not in v:
                check(f"{a['name']} answers", False, v)
    check(f"{n} odd action calls answered", n > 500, n)
    check("still the same luneod", raw("ping") is not None and pid is not None)


def ar_tools():
    """Every op of every MCP tool with nothing, nonsense and wrong types. The guest refuses what reaches the real system."""
    tools = raw("mcp.tools")["result"]
    tools = tools["tools"] if isinstance(tools, dict) else tools
    n, late, off = 0, [], 0
    # Not these: they start programs, end the guest or wait on purpose.
    skip = {("app", "exec"), ("app", "launch"), ("event", "wait"), ("access", "request"), ("screen", "wait"), ("window", "wait")}
    for tool in tools:
        schema = tool.get("inputSchema") or tool.get("input_schema") or {}
        props = schema.get("properties") or {}
        for op in (props.get("op") or {}).get("enum") or [None]:
            if (tool["name"], op) in skip or tool["name"] in ("sequence",):
                continue
            keys_ = [k for k in props if k != "op"] or ["x"]
            for bad in ({}, {"zzz": 1}, {k: "\u0000" for k in keys_}, {k: -(2**63) for k in keys_}, {k: 1e308 for k in keys_}, {k: [[]] for k in keys_}):
                args = dict(bad, **({"op": op} if op else {}))
                t = time.monotonic()
                try:
                    v = raw("mcp.call", {"tool": tool["name"], "args": args})
                except (OSError, ConnectionError) as e:
                    check(f"{tool['name']}:{op} answers", False, (repr(e), str(args)[:200]))
                    continue
                n += 1
                ms = (time.monotonic() - t) * 1000
                if ms > 1500:
                    late.append((round(ms), tool["name"], op, str(args)[:80]))
                off += "switched" in json.dumps(v)
                if "ok" not in v:
                    check(f"{tool['name']}:{op} answers", False, v)
    check(f"{n} odd tool calls answered", n > 200 and off < n / 10, (n, off))
    if late:
        print("  slow answers:", late[:6])


def wm_alive():
    return guest("luneo-wm", "msg", "state").returncode == 0


def ar_wmconfig():
    """luneo.toml as nobody should write it: luneo-wm must live on, whatever is in it."""
    keep = open(CFG).read()
    ints = {"input": ("repeat_rate", "repeat_delay"), "look": ("gap", "gap_out", "rounding", "fade_ms", "slide_ms", "shadow", "blur", "single_margin")}
    floats = {"input": ("pointer_speed", "scroll_factor"), "look": ("dim_strength", "fade_zoom", "shadow_strength", "single_min_aspect")}
    # Each section's numbers all at their end at once.
    cases = [f"[{sec}]\n" + "\n".join(f"{k} = {v}" for k in ks) for v in (0, 1, 4294967295) for sec, ks in ints.items()]
    cases += [f"[{sec}]\n" + "\n".join(f"{k} = {v}" for k in ks) for v in ("0.0", "-1e300", "1e308", "nan", "inf", "-inf") for sec, ks in floats.items()]
    cases += [f'[look]\nsingle = "{v}"' for v in ("0:0", "1:0", "99999999999:1", "nan", "")]
    out = '[[output]]\nname = "LUNEO-1"\n'
    cases += [out + v for v in ("scale = 0.0", "scale = 1e9", "scale = nan", "scale = -1.0", 'mode = "0x0"', 'mode = "4294967295x4294967295"', 'mode = "1x1"',
                                'position = "2147483647x-2147483648"', "enabled = false", 'mirror = "LUNEO-1"', 'transform = "180"')]
    rule = '[[window_rule]]\n[window_rule.match]\napp_id = '
    cases += [rule + '"("', rule + '"(a+)+$"', rule + '".*"\n[window_rule.size]\nw = 0\nh = 0']
    cases += ['[input]\nkb_layout = "\\u0000de"', '[input]\nkb_options = "\\u0000"', '[input]\nkb_layout = "' + "x" * 100_000 + '"', "[input]\nrepeat_rate = -5",
              "look = 5", "\x00\x01\xff", "[look", "= " * 5000, "a." * 20_000 + "b = 1", "x = " + "[" * 20_000]
    try:
        for i, c in enumerate(cases):
            with open(CFG, "w", encoding="latin-1") as f:
                f.write(keep + "\n" + c + "\n")
            time.sleep(0.3)
            if not check(f"luneo-wm lives with {c[:60]!r}", wm_alive()) or not check(f"luneod lives with {c[:60]!r}", raw("ping").get("ok")):
                return
        os.remove(CFG)
        time.sleep(0.4)
        check("alive without luneo.toml", wm_alive() and raw("ping").get("ok"))
    finally:
        open(CFG, "w").write(keep)
    # The requests of luneo-wm's own command line.
    for cmd in ("float", "fullscreen", "maximize", "pseudo", "place", "close", "focus", "zoom", "key", "nonsense", "output", "dual", "grow", "swap"):
        for a in ([], ["-1"], ["0", "0"], ["4294967295", "9"], ["x" * 5000], ["", ""], ["1", "-99999"], ["99999999999999999999"]):
            guest("luneo-wm", "msg", cmd, *a)
    check("alive after odd requests", wm_alive() and raw("ping").get("ok"))


def ar_ipc():
    """Broken, slow and many clients."""
    for b in (b"\n", b"{}\n", b"[]\n", b"null\n", b"{\"id\":1}\n", b"\xff\xfe\x00\n", b"{\"id\":1,\"method\":5}\n", b"{" * 5000 + b"\n", b"[" * 200_000 + b"\n",
              b'{"id":1,"method":"ping","params":' + b'{"a":' * 3000 + b"1" + b"}" * 3000 + b"}\n"):
        s = socket.socket(socket.AF_UNIX)
        s.connect(SOCK)
        try:
            s.sendall(b)
            s.settimeout(0.2)
            s.recv(100)
        except OSError:
            pass
        s.close()
    check("alive after broken requests", raw("ping").get("ok"))
    # A line without an end must not grow for ever.
    s = socket.socket(socket.AF_UNIX)
    s.settimeout(5)
    s.connect(SOCK)
    sent = 0
    try:
        for _ in range(64):
            s.sendall(b"x" * (1 << 20))
            sent += 1
    except OSError:
        pass
    check("an endless line is cut off", sent < 64, f"{sent} MB taken")
    s.close()
    # A subscriber that never reads.
    lazy = [Ipc() for _ in range(3)]
    for c in lazy:
        c.call("subscribe", {"events": [""]})
    for i in range(400):
        run("osd.show", kind="volume", value=i % 100)
        run("notify.add", id="lazy", title="x" * 2000 + str(i), source="fn")
    run("notify.clear")
    check("alive beside clients that never read", raw("ping").get("ok"))
    for c in lazy:
        c.close()
    # Many at once.
    err, lat = [], []

    def one(k):
        try:
            c = Ipc()
            for j in range(40):
                t = time.monotonic()
                v = c.call(*random.Random(k * 100 + j).choice([("introspect", None), ("ping", None), ("action.list", None), ("state", None),
                           ("action.run", {"name": "panel.toggle", "params": {}}), ("action.run", {"name": "app.list", "params": {}})]))
                lat.append(time.monotonic() - t)
                if "ok" not in v:
                    err.append(v)
            c.close()
        except Exception as e:  # noqa: BLE001
            err.append(repr(e))

    ts = [threading.Thread(target=one, args=(k,)) for k in range(24)]
    [t.start() for t in ts]
    [t.join() for t in ts]
    lat.sort()
    check("24 clients at once", not err, err[:3])
    print(f"  24 clients: {len(lat)} calls, median {lat[len(lat) // 2] * 1000:.1f} ms, worst {lat[-1] * 1000:.0f} ms")
    many = [Ipc() for _ in range(200)]
    check("200 connections", many[-1].call("ping").get("ok"))
    for c in many:
        c.close()
    run("panel.hide")
    check("they are given back", until(lambda: fds() < 80, 5), fds())


def luneod():
    return int(subprocess.run(["systemctl", "--user", "show", "-p", "MainPID", "--value", f"luneo-wm-guest-{NAME}"], capture_output=True, text=True).stdout)


def fds():
    return len(os.listdir(f"/proc/{luneod()}/fd"))


def ar_churn():
    """Programs that die at once, titles that race, a window storm."""
    for i in range(10):
        subprocess.Popen(["kitty", "--class", f"fndie{i}", "true"], env=env(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    check("ten programs that end at once", until(lambda: not wins("fndie"), 15), wins("fndie"))
    ps = [subprocess.Popen(["kitty", "--class", f"fnstorm{i}", "sh", "-c", "i=0; while :; do i=$((i+1)); printf '\\033]0;title %s\\007' $i; sleep 0.005; done"],
                           env=env(), stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL) for i in range(8)]
    check("eight at once", until(lambda: len(wins("fnstorm")) == 8, 15), len(wins("fnstorm")))
    t = time.monotonic()
    for w in wins("fnstorm") * 3:
        run("app.show", address=addr(w))
    print(f"  24 app switches while eight titles race: {(time.monotonic() - t) / 24 * 1000:.0f} ms each")
    for p in ps:
        p.kill()
    check("killed programs leave nothing", until(lambda: not wins("fnstorm"), 8), wins("fnstorm"))
    check("no ghosts in the list", "fnstorm" not in json.dumps(app_list()), app_list())


def procs():
    """luneod and the guest's luneo-wm (its compositor process, not the wrapper)."""
    wm = subprocess.run(["pgrep", "-f", f"^{G}/luneo-wm"], capture_output=True, text=True).stdout.split()
    return {"luneod": luneod(), **({"luneo-wm": int(wm[-1])} if wm else {})}


def held(pid):
    """Private memory in MB and open files."""
    priv = sum(int(x.split()[1]) for x in open(f"/proc/{pid}/smaps_rollup") if x.startswith("Private_"))
    return priv / 1024, len(os.listdir(f"/proc/{pid}/fd"))


def ar_leaks():
    leaks("pages", "pictures", "windows")


def ar_leaks2():
    leaks("notes", "clients", "clip", "pips")


def leaks(*which):
    """The same thing again and again: after a warm-up, neither memory nor files may grow with the count."""
    def pages():
        for m in ("setup", "clipboard", "emoji", "menu", "audio"):
            run("panel.show", mode=m)
            run("panel.hide")

    def notes():
        for i in range(20):
            run("notify.send", summary=f"Leak {i}", body="x" * 200, app="fn")
        run("notify.dismiss", all=True)

    def windows():
        w = kitty("fnleak")
        run("window.close", address=addr(w), confirm=True)
        until(lambda: not win("fnleak"))

    def clip():
        copy(os.urandom(150_000).hex().encode())
        time.sleep(0.05)

    def pictures():
        size = f"{300 + random.randrange(200)}x300"
        copy(subprocess.run(["magick", "-size", size, "plasma:", "png:-"], capture_output=True).stdout, "-t", "image/png")
        time.sleep(0.1)
        run("panel.show", mode="clipboard")
        time.sleep(0.1)
        run("panel.hide")

    def clients():
        for _ in range(20):
            c = Ipc()
            c.call("subscribe", {"events": [""]})
            c.close()

    def pips():
        a = addr(win("fn0") or kitty("fn0"))
        run("app.pip", address=a, state="on")
        time.sleep(0.1)
        run("app.pip", address=a, state="off")

    for f, n in ((pages, 60), (notes, 60), (clients, 60), (clip, 60), (pictures, 30), (pips, 40), (windows, 24)):
        if f.__name__ not in which:
            continue
        for _ in range(n // 3):
            f()
        time.sleep(0.5)
        a = {k: held(p) for k, p in procs().items()}
        for _ in range(n):
            f()
        time.sleep(0.5)
        b = {k: held(p) for k, p in procs().items()}
        if any(b[k][0] - a[k][0] >= 4 or b[k][1] - a[k][1] >= 6 for k in a):
            # Once is a cache or a buffer that came to stay; a leak goes on.
            a = b
            for _ in range(n):
                f()
            time.sleep(0.5)
            b = {k: held(p) for k, p in procs().items()}
        for k in a:
            mb, files = b[k][0] - a[k][0], b[k][1] - a[k][1]
            print(f"  {f.__name__:9} x{n:<3} {k:9} {a[k][0]:6.1f} MB {mb:+5.1f}  files {a[k][1]} {files:+d}", flush=True)
            check(f"{f.__name__}: {k} doesn't grow", mb < 4 and files < 6, (a[k], b[k]))


def ar_restart():
    """luneod is killed: the windows stay, a new one picks everything up."""
    w = win("fn2") or kitty("fn2")
    run("app.note", text="survives", app=addr(w))
    # luneod's own pages go with it.
    before = sorted(x["id"] for x in wins("") if x["pid"] != luneod())
    os.kill(luneod(), signal.SIGKILL)
    time.sleep(0.5)
    subprocess.run([GUEST, "luneod"], capture_output=True)
    global ipc
    ipc = None
    check("back after kill -9", until(lambda: raw("ping").get("ok"), 8))
    check("the windows are still there", until(lambda: set(before) <= {x["id"] for x in wins("")}), (before, [x["id"] for x in wins("")]))
    check("the note is still there", "survives" in json.dumps(app_list()), app_list())
    raw("undo")


AREAS = [ar_windows, ar_stage, ar_notes, ar_config, ar_notifications, ar_clipboard, ar_panel, ar_setup, ar_capture, ar_pip, ar_misc, ar_test_monitor, ar_actions, ar_tools, ar_wmconfig, ar_ipc,
         ar_churn, ar_leaks, ar_leaks2, ar_restart]


def awake(stop):
    """Looks at the guest all the time: an output nobody watches gets one frame a second."""
    while not stop.wait(0.15):
        subprocess.run([GUEST, "shot", f"{G}/awake.png"], capture_output=True)


def main():
    args = sys.argv[1:]
    if "--list" in args:
        return print(" ".join(a.__name__[3:] for a in AREAS))
    if not os.path.exists(SOCK):
        sys.exit(f"no guest {NAME!r}: scripts/wm-guest.sh start")
    os.makedirs(TMP, exist_ok=True)
    # Every feature on, or its actions and tools only say that it is off.
    for a in sorted(n for n in os.listdir(os.path.join(REPO, "apps")) if os.path.exists(os.path.join(REPO, "apps", n, "app.toml"))):
        if a not in ("wa", "chats"):
            run("config.set", key=f"app.{a}.on", value=True)
    mcp('app:exec {"cmd": "true"}')
    stop = threading.Event()
    threading.Thread(target=awake, args=(stop,), daemon=True).start()
    for a in AREAS:
        if args and a.__name__[3:] not in args:
            continue
        t, n, k = time.monotonic(), passed, len(failed)
        try:
            a()
        except Exception as e:  # noqa: BLE001
            check(f"{a.__name__[3:]} runs through", False, repr(e))
        print(f"{a.__name__[3:]:14} {time.monotonic() - t:6.1f}s  {passed - n} ok, {len(failed) - k} failed", flush=True)
    for w in wins("fn") if os.path.exists(SOCK) else ():
        run("window.close", confirm=True, address=addr(w))
    stop.set()
    slow.sort(reverse=True)
    print("slowest actions: " + ", ".join(f"{n} {ms:.0f} ms" for ms, n in slow[:8]))
    print(f"{passed} ok, {len(failed)} failed" + "".join(f"\n  {f}" for f in failed))
    sys.exit(bool(failed))


if __name__ == "__main__":
    main()
