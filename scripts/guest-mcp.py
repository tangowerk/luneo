#!/usr/bin/env python3
"""Calls luneo MCP tools on the guest desktop (scripts/wm-guest.sh), one connection for all calls.

  scripts/guest-mcp.py 'mouse:click {"x": 400, "y": 300}' 'keyboard:type {"text": "hi"}' …

Each argument is `group:op {json params}`. Coordinates are pixels of the guest's screen
(monitor LUNEO-1). The guest is the checkout's own (scripts/guest-name.sh). Prints each result's text (images only with GUEST_MCP_IMG=DIR, saved there). The guest grants access
itself; nothing here reaches the user's screen.
"""
import base64
import json
import os
import subprocess
import sys
import time

# The guest of this checkout (scripts/guest-name.sh): LUNEO_GUEST_NAME, else .luneo-guest-name.
env = dict(os.environ)
name_file = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", ".luneo-guest-name")
if not env.get("LUNEO_GUEST_NAME") and os.path.exists(name_file):
    env["LUNEO_GUEST_NAME"] = open(name_file).read().strip()
p = subprocess.Popen(["luneo", "mcp", "--guest"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True, env=env)
n = 0


def rpc(method, params=None, note=False):
    global n
    msg = {"jsonrpc": "2.0", "method": method}
    if params is not None:
        msg["params"] = params
    if not note:
        n += 1
        msg["id"] = n
    p.stdin.write(json.dumps(msg) + "\n")
    p.stdin.flush()
    if note:
        return None
    while True:
        r = json.loads(p.stdout.readline())
        if r.get("id") == n:
            return r


rpc("initialize", {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "guest-mcp", "version": "1"}})
rpc("notifications/initialized", note=True)
shots = 0
for arg in sys.argv[1:]:
    name, _, rest = arg.partition(" ")
    group, _, op = name.partition(":")
    args = json.loads(rest) if rest.strip() else {}
    args["op"] = op
    r = rpc("tools/call", {"name": group, "arguments": args})
    if "error" in r:
        print(f"{name}: error {r['error']}")
        continue
    for c in r["result"].get("content", []):
        if c.get("type") == "text":
            print(f"{name}: {c['text'][:int(os.environ.get('GUEST_MCP_MAX', '600'))]}")
        elif c.get("type") == "image" and os.environ.get("GUEST_MCP_IMG"):
            # GUEST_MCP_IMG=DIR keeps the images: DIR/<call number>-<k>.png
            shots += 1
            f = os.path.join(os.environ["GUEST_MCP_IMG"], f"{n}-{shots}.png")
            with open(f, "wb") as out:
                out.write(base64.b64decode(c["data"]))
            print(f"{name}: image {f}")
# GUEST_MCP_HOLD=SECONDS keeps the connection open afterwards (a test monitor stays owned by it).
if os.environ.get("GUEST_MCP_HOLD"):
    time.sleep(float(os.environ["GUEST_MCP_HOLD"]))
p.stdin.close()
p.wait(timeout=10)
