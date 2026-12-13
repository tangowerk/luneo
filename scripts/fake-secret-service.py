#!/usr/bin/env python3
"""A tiny fake Secret Service (org.freedesktop.secrets) for tests on a private session bus.

Never run it on the user's own session bus: it would take over the name of the real keyring.
It refuses unless --bus is given explicitly.

    scripts/fake-secret-service.py --bus unix:path=$XDG_RUNTIME_DIR/luneo-guest-c/bus --state /tmp/x/ss.json

State (JSON, re-read on every call, so a test can edit it while the fake runs):
    {"locked": false, "default": true, "items": {"1": {"label": "...", "attrs": {...}, "secret": "..."}}}
`locked` locks the one collection ("login"); `default: false` removes the default alias (no keyring).
Only the "plain" session algorithm. Secrets are never printed.
"""

import argparse
import json
import os
import sys

from gi.repository import Gio, GLib

BASE = "/org/freedesktop/secrets"
COLL = BASE + "/collection/login"

XML = """
<node>
  <interface name="org.freedesktop.Secret.Service">
    <method name="OpenSession"><arg type="s" direction="in"/><arg type="v" direction="in"/>
      <arg type="v" direction="out"/><arg type="o" direction="out"/></method>
    <method name="SearchItems"><arg type="a{ss}" direction="in"/>
      <arg type="ao" direction="out"/><arg type="ao" direction="out"/></method>
    <method name="GetSecrets"><arg type="ao" direction="in"/><arg type="o" direction="in"/>
      <arg type="a{o(oayays)}" direction="out"/></method>
    <method name="ReadAlias"><arg type="s" direction="in"/><arg type="o" direction="out"/></method>
    <method name="Unlock"><arg type="ao" direction="in"/><arg type="ao" direction="out"/><arg type="o" direction="out"/></method>
    <method name="Lock"><arg type="ao" direction="in"/><arg type="ao" direction="out"/><arg type="o" direction="out"/></method>
  </interface>
  <interface name="org.freedesktop.Secret.Collection">
    <method name="CreateItem"><arg type="a{sv}" direction="in"/><arg type="(oayays)" direction="in"/><arg type="b" direction="in"/>
      <arg type="o" direction="out"/><arg type="o" direction="out"/></method>
    <property name="Locked" type="b" access="read"/>
    <property name="Label" type="s" access="read"/>
  </interface>
  <interface name="org.freedesktop.Secret.Item">
    <method name="Delete"><arg type="o" direction="out"/></method>
    <property name="Locked" type="b" access="read"/>
  </interface>
</node>
"""

NODE = Gio.DBusNodeInfo.new_for_xml(XML)
IFACE = {i.name: i for i in NODE.interfaces}


class Fake:
    def __init__(self, conn, state):
        self.conn = conn
        self.state_path = state
        self.registered = {}
        self.sessions = 0
        if not os.path.exists(state):
            self.save({"locked": False, "default": True, "items": {}})
        conn.register_object(BASE, IFACE["org.freedesktop.Secret.Service"], self.call, None, None)
        conn.register_object(COLL, IFACE["org.freedesktop.Secret.Collection"], self.call, self.prop, None)
        # gnome-keyring also serves the default collection under its alias path.
        conn.register_object(BASE + "/aliases/default", IFACE["org.freedesktop.Secret.Collection"], self.call, self.prop, None)
        for k in self.load()["items"]:
            self.reg_item(k)

    def load(self):
        with open(self.state_path) as f:
            return json.load(f)

    def save(self, s):
        tmp = self.state_path + ".tmp"
        with open(tmp, "w") as f:
            json.dump(s, f)
        os.replace(tmp, self.state_path)

    def reg_item(self, k):
        path = f"{COLL}/{k}"
        if path not in self.registered:
            self.registered[path] = self.conn.register_object(path, IFACE["org.freedesktop.Secret.Item"], self.call, self.prop, None)
        return path

    def prop(self, conn, sender, path, iface, name):
        s = self.load()
        if name == "Locked":
            return GLib.Variant("b", bool(s.get("locked")))
        if name == "Label":
            return GLib.Variant("s", "Login")
        return None

    def call(self, conn, sender, path, iface, method, params, inv):
        s = self.load()
        locked = bool(s.get("locked"))
        args = params.unpack()
        print(f"fake-secret-service: {iface.rsplit('.', 1)[-1]}.{method}", file=sys.stderr, flush=True)
        if method == "OpenSession":
            if args[0] != "plain":
                inv.return_dbus_error("org.freedesktop.DBus.Error.NotSupported", "only plain")
                return
            self.sessions += 1
            inv.return_value(GLib.Variant("(vo)", (GLib.Variant("s", ""), f"{BASE}/session/s{self.sessions}")))
        elif method == "SearchItems":
            want = args[0]
            # Items a test wrote into the state file get their object here.
            hits = [self.reg_item(k) for k, it in s["items"].items() if all(it["attrs"].get(a) == v for a, v in want.items())]
            inv.return_value(GLib.Variant("(aoao)", ([] if locked else hits, hits if locked else [])))
        elif method == "GetSecrets":
            items, session = args
            out = {}
            for p in items:
                k = p.rsplit("/", 1)[-1]
                if not locked and k in s["items"]:
                    out[p] = (session, b"", s["items"][k]["secret"].encode(), "text/plain")
            inv.return_value(GLib.Variant("(a{o(oayays)})", (out,)))
        elif method == "ReadAlias":
            inv.return_value(GLib.Variant("(o)", (COLL if s.get("default", True) and args[0] == "default" else "/",)))
        elif method in ("Unlock", "Lock"):
            # Unlocking needs the user (a prompt); tests edit the state file instead.
            inv.return_value(GLib.Variant("(aoo)", ([], "/" if method == "Lock" else f"{BASE}/prompt/p1")))
        elif method == "CreateItem":
            props, secret, replace = args
            if locked:
                inv.return_value(GLib.Variant("(oo)", ("/", f"{BASE}/prompt/p1")))
                return
            attrs = props.get("org.freedesktop.Secret.Item.Attributes", {})
            label = props.get("org.freedesktop.Secret.Item.Label", "")
            key = None
            if replace:
                key = next((k for k, it in s["items"].items() if it["attrs"] == attrs), None)
            if key is None:
                key = str(max([int(k) for k in s["items"]] + [0]) + 1)
            s["items"][key] = {"label": label, "attrs": attrs, "secret": bytes(secret[2]).decode()}
            self.save(s)
            inv.return_value(GLib.Variant("(oo)", (self.reg_item(key), "/")))
        elif method == "Delete":
            if locked:
                inv.return_value(GLib.Variant("(o)", (f"{BASE}/prompt/p1",)))
                return
            k = path.rsplit("/", 1)[-1]
            s["items"].pop(k, None)
            self.save(s)
            reg = self.registered.pop(path, None)
            if reg:
                self.conn.unregister_object(reg)
            inv.return_value(GLib.Variant("(o)", ("/",)))
        else:
            inv.return_dbus_error("org.freedesktop.DBus.Error.UnknownMethod", method)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bus", required=True, help="address of the private test bus")
    ap.add_argument("--state", required=True)
    a = ap.parse_args()
    if a.bus == os.environ.get("DBUS_SESSION_BUS_ADDRESS") and "luneo-guest" not in a.bus:
        sys.exit("refusing: that looks like the user's own session bus")
    flags = Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION
    conn = Gio.DBusConnection.new_for_address_sync(a.bus, flags, None, None)
    Fake(conn, a.state)
    loop = GLib.MainLoop()

    def lost(*_):
        print("fake-secret-service: name lost", file=sys.stderr)
        loop.quit()

    Gio.bus_own_name_on_connection(conn, "org.freedesktop.secrets", Gio.BusNameOwnerFlags.DO_NOT_QUEUE, lambda *_: print("fake-secret-service: ready", file=sys.stderr, flush=True), lost)
    loop.run()


if __name__ == "__main__":
    main()
