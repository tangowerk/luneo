#!/usr/bin/env python3
"""Smoke test for luneo-wa against a linked account (B-116).

Usage: scripts/wa-selftest.py LUNEO_WA_BINARY STORE_DIR

Runs luneo-wa with LUNEO_WA_SELF_ONLY=1: it sends one test message to the account's own chat
("Message yourself") and checks that a send to any other chat is refused. Prints only counts and
yes/no results, never names, message texts or numbers.
"""
import json, subprocess, sys, time, threading

if len(sys.argv) != 3:
    sys.exit(__doc__)
p = subprocess.Popen([sys.argv[1], "--dir", sys.argv[2, "--stdio"]], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
                     env={"LUNEO_WA_SELF_ONLY": "1", "PATH": "/usr/bin", "HOME": "/nonexistent"})
evs = []


def reader():
    for line in p.stdout:
        evs.append(json.loads(line))


threading.Thread(target=reader, daemon=True).start()


def send(**c):
    p.stdin.write(json.dumps(c) + "\n")
    p.stdin.flush()


def wait(pred, t=20):
    end = time.time() + t
    while time.time() < end:
        for e in list(evs):
            if pred(e):
                return e
        time.sleep(0.1)


st = wait(lambda e: e.get("ev") == "status" and e["state"] == "connected")
print("connected:", bool(st), {k: st[k] for k in ("chats", "messages")} if st else None)
send(cmd="chats", req=1)
r = wait(lambda e: e.get("req") == 1) or {"chats": []}
chats = r["chats"]
own = [c["id"] for c in chats if c["self"]] or ([st["own_chat"]] if st and st.get("own_chat") else [])
print("chats:", len(chats), "own chat known:", bool(own))
if own:
    cid = own[0]
    send(cmd="send", req=2, chat=cid, text="luneo-wa test: message to myself")
    r = wait(lambda e: e.get("req") == 2) or {}
    print("send to own chat ok:", r.get("ok"), r.get("error") or "")
    print("msg event for it:", bool(wait(lambda e: e.get("ev") == "msg" and e["msg"]["mine"])))
    send(cmd="open", req=3, chat=cid, limit=20)
    r = wait(lambda e: e.get("req") == 3) or {"messages": []}
    print("open own chat: messages", len(r["messages"]), "kinds", sorted({x["kind"] for x in r["messages"]}))
    other = next((c for c in chats if not c["self"]), None)
    if other:
        send(cmd="send", req=4, chat=other["id"], text="must not be sent")
        r = wait(lambda e: e.get("req") == 4) or {}
        print("send to another chat refused:", not r.get("ok"))
print("waiting 25 s for live events …")
time.sleep(25)
print("event kinds:", sorted({e.get("ev") for e in evs}))
send(cmd="quit")
p.wait(timeout=10)
print("exit", p.returncode)
