#!/usr/bin/env python3
"""Portal client for tests of luneo's xdg-desktop-portal backend (W7), against a guest's bus.

    scripts/portal-test.py serve                  start xdg-desktop-portal on the wm guest's bus
                                                  (transient unit, luneo's portal files from contrib/)
    scripts/portal-test.py unserve                stop it
    scripts/portal-test.py cast [monitor|window] [--frames DIR|fake] [--n N] [--cursor] [--close-after S]
                                                  ScreenCast: asks, waits for the yes in the guest's
                                                  popup (held), then pulls N frames through the portal's
                                                  PipeWire remote into DIR (PNG) with gst-launch
    scripts/portal-test.py shot [--interactive]   Screenshot: prints the uri (interactive: asks what)
    scripts/portal-test.py color                  PickColor: prints the colour
    scripts/portal-test.py open [--multiple] [--directory] [--folder DIR] [--close-after S]
                                                  FileChooser.OpenFile (filters Images / All files,
                                                  a choice and a check box): prints the answer
    scripts/portal-test.py save [--name N] [--folder DIR] [--files A,B]
                                                  SaveFile (types PNG / JPEG), or SaveFiles with --files
    scripts/portal-test.py remote [--move X,Y] [--click] [--type TEXT] [--wait S]
                                                  RemoteDesktop (+ ScreenCast of a monitor): moves
                                                  the pointer to X,Y of the stream (default 100,100),
                                                  clicks there, types TEXT (ASCII letters)

The choice itself is made in the guest (scripts/wm-guest.sh run luneo-wm msg key Return …):
never on the user's desktop. Frames only come from the portal's restricted remote (the client
sees the granted node, nothing else), so a wrong id can't fall back to a camera.
"""
import json
import os
import subprocess
import sys
import time

import gi

gi.require_version("Gio", "2.0")
from gi.repository import Gio, GLib  # noqa: E402

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
RUN = os.environ["XDG_RUNTIME_DIR"]


def guest_dir():
    name = os.environ.get("LUNEO_GUEST_NAME")
    if not name and os.path.exists(os.path.join(REPO, ".luneo-guest-name")):
        name = open(os.path.join(REPO, ".luneo-guest-name")).read().strip()
    return os.path.join(RUN, "luneo-wm-guest" + (f"-{name}" if name else "")), name


G, NAME = guest_dir()
BUS = f"unix:path={G}/bus"
UNIT = "luneo-portal-test" + (f"-{NAME}" if NAME else "")
DEST = "org.freedesktop.portal.Desktop"
PATH = "/org/freedesktop/portal/desktop"


def serve():
    conf = os.path.join(G, "portal-conf", "xdg-desktop-portal")
    os.makedirs(conf, exist_ok=True)
    # No default backend: nothing else (GTK file chooser …) may start on the guest's bus.
    with open(os.path.join(conf, "luneo-portals.conf"), "w") as f:
        f.write("[preferred]\ndefault=none\n"
                "org.freedesktop.impl.portal.ScreenCast=luneo\n"
                "org.freedesktop.impl.portal.Screenshot=luneo\n"
                "org.freedesktop.impl.portal.RemoteDesktop=luneo\n"
                "org.freedesktop.impl.portal.Access=luneo\n"
                "org.freedesktop.impl.portal.FileChooser=luneo\n")
    subprocess.run(["systemctl", "--user", "stop", UNIT], stderr=subprocess.DEVNULL)
    subprocess.check_call([
        "systemd-run", "--user", "--quiet", "--collect", f"--unit={UNIT}",
        "-E", f"DBUS_SESSION_BUS_ADDRESS={BUS}", "-E", "XDG_CURRENT_DESKTOP=luneo",
        "-E", f"XDG_DESKTOP_PORTAL_DIR={REPO}/contrib/portal", "-E", f"XDG_CONFIG_HOME={G}/portal-conf",
        "/usr/lib/xdg-desktop-portal", "-r", "-v",
    ])
    bus = connect()
    for _ in range(50):
        try:
            v = bus.call_sync(DEST, PATH, "org.freedesktop.DBus.Properties", "Get",
                              GLib.Variant("(ss)", ("org.freedesktop.portal.ScreenCast", "version")),
                              None, 0, 1000, None)
            print(json.dumps({"serving": True, "screencast_version": v.unpack()[0]}))
            return
        except GLib.Error:
            time.sleep(0.1)
    sys.exit("xdg-desktop-portal did not come up (journalctl --user -u " + UNIT + ")")


def connect():
    return Gio.DBusConnection.new_for_address_sync(
        BUS, Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, None, None)


class Client:
    def __init__(self):
        self.bus = connect()
        self.sender = self.bus.get_unique_name()[1:].replace(".", "_")
        self.n = 0
        self.loop = GLib.MainLoop()

    def token(self):
        self.n += 1
        return f"luneotest{os.getpid()}_{self.n}"

    def request(self, iface, method, args_fmt, args, timeout=150, close_after=None):
        """Calls a portal method with a handle_token and waits for its Response. close_after: the
        client gives up after that many seconds (Request.Close) instead of waiting."""
        tok = self.token()
        handle = f"/org/freedesktop/portal/desktop/request/{self.sender}/{tok}"
        out = {}

        def on_response(_c, _s, _p, _i, _sig, params):
            out["code"], out["results"] = params.unpack()
            self.loop.quit()

        sub = self.bus.signal_subscribe(DEST, "org.freedesktop.portal.Request", "Response", handle, None,
                                        Gio.DBusSignalFlags.NONE, on_response)
        args = list(args)
        args[-1] = dict(args[-1], handle_token=GLib.Variant("s", tok))
        self.bus.call_sync(DEST, PATH, iface, method, GLib.Variant(args_fmt, tuple(args)), None, 0, 5000, None)
        tid = GLib.timeout_add_seconds(timeout, lambda: self.loop.quit() or False)
        if close_after is not None:
            def close():
                self.bus.call_sync(DEST, handle, "org.freedesktop.portal.Request", "Close", None, None, 0, 5000, None)
                out["code"], out["results"] = "closed", {}
                self.loop.quit()
                return False
            GLib.timeout_add(int(close_after * 1000), close)
        self.loop.run()
        if "code" in out:
            GLib.source_remove(tid)
        self.bus.signal_unsubscribe(sub)
        if "code" not in out:
            sys.exit(f"{method}: no response in {timeout} s")
        return out["code"], out["results"]

    def session(self, iface):
        stok = self.token()
        code, res = self.request(iface, "CreateSession", "(a{sv})",
                                 [{"session_handle_token": GLib.Variant("s", stok)}])
        if code != 0:
            sys.exit(f"CreateSession: response {code}")
        return res["session_handle"]

    def open_remote(self, session):
        r, fds = self.bus.call_with_unix_fd_list_sync(
            DEST, PATH, "org.freedesktop.portal.ScreenCast", "OpenPipeWireRemote",
            GLib.Variant("(oa{sv})", (session, {})), GLib.VariantType("(h)"), 0, 5000, None, None)
        return fds.get(r.unpack()[0])


def pull(fd, node, frames, n):
    """frames: a folder for PNGs, or "fake" (count only, for CPU numbers)."""
    t0 = time.monotonic()
    src = ["gst-launch-1.0", "-q", "pipewiresrc", f"fd={fd}", f"path={node}",
           "stream-properties=props,node.dont-fallback=true", f"num-buffers={n}", "!"]
    if frames == "fake":
        sink = ["video/x-raw,format=BGRx", "!", "fakesink", "sync=false"]
    else:
        os.makedirs(frames, exist_ok=True)
        sink = ["videoconvert", "!", "pngenc", "!", "multifilesink", f"location={frames}/f%03d.png"]
    secs = str(max(20, n // 20))
    p = subprocess.run(["timeout", "-s", "INT", secs] + src + sink, pass_fds=(fd,), capture_output=True, text=True)
    got = n if frames == "fake" and p.returncode == 0 else (
        len([f for f in os.listdir(frames) if f.endswith(".png")]) if frames != "fake" else -1)
    return {"frames": got, "seconds": round(time.monotonic() - t0, 2), "gst_exit": p.returncode,
            "gst_err": p.stderr.strip()[-300:]}


def cast(argv):
    kind = argv[0] if argv and not argv[0].startswith("--") else "monitor"
    frames = argv[argv.index("--frames") + 1] if "--frames" in argv else os.path.join(G, "portal-frames")
    n = int(argv[argv.index("--n") + 1]) if "--n" in argv else 30
    c = Client()
    s = c.session("org.freedesktop.portal.ScreenCast")
    code, _ = c.request("org.freedesktop.portal.ScreenCast", "SelectSources", "(oa{sv})", [s, {
        "types": GLib.Variant("u", 1 if kind == "monitor" else 2),
        "cursor_mode": GLib.Variant("u", 2 if "--cursor" in argv else 1)}])
    if code != 0:
        sys.exit(f"SelectSources: response {code}")
    print(json.dumps({"asking": True}), flush=True)
    t0 = time.monotonic()
    close_after = float(argv[argv.index("--close-after") + 1]) if "--close-after" in argv else None
    code, res = c.request("org.freedesktop.portal.ScreenCast", "Start", "(osa{sv})", [s, "", {}],
                          close_after=close_after)
    out = {"response": code, "waited": round(time.monotonic() - t0, 2)}
    if code == 0:
        streams = res.get("streams", [])
        out["streams"] = [[node, props] for node, props in streams]
        if streams:
            fd = c.open_remote(s)
            out.update(pull(fd, streams[0][0], frames, n))
    print(json.dumps(out), flush=True)
    close(c, s)


def close(c, s):
    try:
        c.bus.call_sync(DEST, s, "org.freedesktop.portal.Session", "Close", None, None, 0, 5000, None)
    except GLib.Error as e:
        print(json.dumps({"close": e.message}))


def shot():
    c = Client()
    code, res = c.request("org.freedesktop.portal.Screenshot", "Screenshot", "(sa{sv})",
                          ["", {"interactive": GLib.Variant("b", "--interactive" in sys.argv)}])
    print(json.dumps({"response": code, "uri": res.get("uri")}))


def color():
    c = Client()
    code, res = c.request("org.freedesktop.portal.Screenshot", "PickColor", "(sa{sv})", ["", {}])
    print(json.dumps({"response": code, "color": res.get("color")}))


def ay(path):
    return GLib.Variant("ay", path.encode() + b"\0")


def chooser(cmd, argv):
    c = Client()
    fc = "org.freedesktop.portal.FileChooser"
    o = {}
    if "--folder" in argv:
        o["current_folder"] = ay(os.path.expanduser(argv[argv.index("--folder") + 1]))
    close_after = float(argv[argv.index("--close-after") + 1]) if "--close-after" in argv else None
    if cmd == "open":
        o["multiple"] = GLib.Variant("b", "--multiple" in argv)
        o["directory"] = GLib.Variant("b", "--directory" in argv)
        o["filters"] = GLib.Variant("a(sa(us))", [("Images", [(1, "image/*")]), ("All files", [(0, "*")])])
        o["choices"] = GLib.Variant("a(ssa(ss)s)", [("enc", "Encoding", [("utf8", "UTF-8"), ("latin1", "Latin-1")], "utf8"),
                                                     ("ro", "Open read-only", [], "false")])
        code, res = c.request(fc, "OpenFile", "(ssa{sv})", ["", "Pick a test file", o], close_after=close_after)
    elif "--files" in argv:
        o["files"] = GLib.Variant("aay", [f.encode() + b"\0" for f in argv[argv.index("--files") + 1].split(",")])
        code, res = c.request(fc, "SaveFiles", "(ssa{sv})", ["", "Save test files", o], close_after=close_after)
    else:
        o["current_name"] = GLib.Variant("s", argv[argv.index("--name") + 1] if "--name" in argv else "frame.png")
        o["filters"] = GLib.Variant("a(sa(us))", [("PNG image", [(0, "*.png")]), ("JPEG image", [(0, "*.jpg"), (0, "*.jpeg")])])
        code, res = c.request(fc, "SaveFile", "(ssa{sv})", ["", "Save a test image", o], close_after=close_after)
    print(json.dumps({"response": code, "results": {k: v for k, v in res.items()}}, default=str))


def remote(argv):
    x, y = map(float, (argv[argv.index("--move") + 1] if "--move" in argv else "100,100").split(","))
    c = Client()
    rd = "org.freedesktop.portal.RemoteDesktop"
    s = c.session(rd)
    code, _ = c.request(rd, "SelectDevices", "(oa{sv})", [s, {"types": GLib.Variant("u", 3)}])
    code2, _ = c.request("org.freedesktop.portal.ScreenCast", "SelectSources", "(oa{sv})",
                         [s, {"types": GLib.Variant("u", 1)}])
    print(json.dumps({"asking": True, "select": [code, code2]}), flush=True)
    code, res = c.request(rd, "Start", "(osa{sv})", [s, "", {}])
    out = {"response": code, "devices": res.get("devices"), "streams": [n for n, _ in res.get("streams", [])]}
    if code == 0 and "--wait" in argv:
        print(json.dumps(out), flush=True)
        time.sleep(float(argv[argv.index("--wait") + 1]))
    if code == 0 and out["streams"]:
        node = out["streams"][0]
        c.bus.call_sync(DEST, PATH, rd, "NotifyPointerMotionAbsolute",
                        GLib.Variant("(oa{sv}udd)", (s, {}, node, x, y)), None, 0, 5000, None)
        out["moved_to"] = [x, y]
        if "--click" in argv:
            for state in (1, 0):
                c.bus.call_sync(DEST, PATH, rd, "NotifyPointerButton",
                                GLib.Variant("(oa{sv}iu)", (s, {}, 272, state)), None, 0, 5000, None)
            out["clicked"] = True
        if "--type" in argv:
            for ch in argv[argv.index("--type") + 1]:
                for state in (1, 0):
                    c.bus.call_sync(DEST, PATH, rd, "NotifyKeyboardKeysym",
                                    GLib.Variant("(oa{sv}iu)", (s, {}, ord(ch), state)), None, 0, 5000, None)
            out["typed"] = True
    time.sleep(0.5)
    print(json.dumps(out), flush=True)
    close(c, s)


def close(c, s):
    try:
        c.bus.call_sync(DEST, s, "org.freedesktop.portal.Session", "Close", None, None, 0, 5000, None)
    except GLib.Error as e:
        print(json.dumps({"close": e.message}))


def main():
    cmd, argv = (sys.argv[1] if len(sys.argv) > 1 else ""), sys.argv[2:]
    if cmd == "serve":
        serve()
    elif cmd == "unserve":
        subprocess.run(["systemctl", "--user", "stop", UNIT])
    elif cmd == "cast":
        cast(argv)
    elif cmd == "shot":
        shot()
    elif cmd == "color":
        color()
    elif cmd == "remote":
        remote(argv)
    elif cmd in ("open", "save"):
        chooser(cmd, argv)
    else:
        sys.exit(__doc__)


if __name__ == "__main__":
    main()
