#!/usr/bin/env python3
"""Functional stress test of luneo in a named guest (scripts/wm-guest.sh), with costs per phase.

Each phase uses one area of luneo through its CLI, the guest MCP and luneo-wm's msg client, and
records for the guest's luneod and luneo-wm: CPU time, context switches, PSS, threads, fds, and
the wall time of every command (its round trip). Nothing reaches the real system: no audio,
network, Bluetooth, power or session actions; sounds are off in the guest config.

  LUNEO_GUEST_NAME=stress scripts/wm-guest.sh start 1920x1080
  LUNEO_GUEST_NAME=stress scripts/stress.py [PHASE …] [--json OUT]

Without PHASE all phases run in order (`--list` names them).
"""
import json
import os
import subprocess
import sys
import threading
import time

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
NAME = os.environ.get("LUNEO_GUEST_NAME") or sys.exit("LUNEO_GUEST_NAME is needed")
G = os.path.join(os.environ["XDG_RUNTIME_DIR"], f"luneo-wm-guest-{NAME}")
GUEST = os.path.join(REPO, "scripts/wm-guest.sh")
HZ = os.sysconf("SC_CLK_TCK")
calls = []  # (phase, command, seconds, ok)
phase_name = ""


def sh(cmd, check=False, timeout=60):
    t = time.monotonic()
    p = subprocess.run(cmd, capture_output=True, text=True, timeout=timeout)
    dt = time.monotonic() - t
    calls.append((phase_name, " ".join(cmd[2:5]) if cmd[0] == GUEST else " ".join(cmd[:3]), dt, p.returncode == 0))
    if check and p.returncode != 0:
        print(f"  ! {' '.join(cmd)}: {p.stderr.strip()[:200]}", file=sys.stderr)
    return p.stdout


def g(*args, **kw):
    """A command inside the guest (luneo, luneo-wm, kitty …)."""
    return sh([GUEST, "run", *args], **kw)


def mcp(*calls_):
    """Guest MCP calls over one connection (`group:op {json}`)."""
    return sh([os.path.join(REPO, "scripts/guest-mcp.py"), *calls_], timeout=120)


def wm_state():
    try:
        return json.loads(g("luneo-wm", "msg", "state"))
    except ValueError:
        return {}


def pids():
    d = subprocess.run(["systemctl", "--user", "show", f"luneo-wm-guest-{NAME}.service", "-p", "MainPID", "--value"],
                       capture_output=True, text=True).stdout.strip()
    w = subprocess.run(["pgrep", "-f", f"luneo-wm --socket wayland-luneo-wm-{NAME}$"], capture_output=True, text=True).stdout.split()
    return {"luneod": int(d) if d and d != "0" else None, "wm": int(w[0]) if w else None}


def sample(pid):
    if not pid:
        return None
    try:
        st = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
        cpu = int(st[11]) + int(st[12])
        ctxt = 0
        for t in os.listdir(f"/proc/{pid}/task"):
            for line in open(f"/proc/{pid}/task/{t}/status"):
                if "ctxt_switches" in line:
                    ctxt += int(line.split()[1])
        pss = anon = 0
        for line in open(f"/proc/{pid}/smaps_rollup"):
            if line.startswith("Pss:"):
                pss = int(line.split()[1])
            elif line.startswith("Pss_Anon:"):
                anon = int(line.split()[1])
        return {"cpu": cpu, "ctxt": ctxt, "pss": pss, "anon": anon, "threads": len(os.listdir(f"/proc/{pid}/task")),
                "fds": len(os.listdir(f"/proc/{pid}/fd"))}
    except (FileNotFoundError, ProcessLookupError):
        return None


def kitty(cls, cmd="sleep 900"):
    unit = f"stress-{NAME}-{cls}"
    subprocess.run(["systemd-run", "--user", "--quiet", "--collect", "-u", unit, "-E", f"KITTY_CACHE_DIRECTORY={G}/kitty", "-E", f"WAYLAND_DISPLAY=wayland-luneo-wm-{NAME}",
                    "kitty", "-o", "confirm_os_window_close=0", "--class", cls, "sh", "-c", cmd])
    for _ in range(60):
        if any(w.get("app_id") == cls for w in wm_state().get("windows", [])):
            return
        time.sleep(0.1)


def windows(prefix="st"):
    return [w for w in wm_state().get("windows", []) if str(w.get("app_id", "")).startswith(prefix)]


# ---------------------------------------------------------------------------------------------
# Phases


def ph_idle():
    time.sleep(20)


def ph_open_apps():
    for i in range(8):
        kitty(f"st{i}")


def ph_switch_apps():
    ws = windows()
    for r in range(5):
        for w in ws:
            g("luneo-wm", "msg", "focus", str(w["id"]))
    for n in range(1, 9):
        g("luneo", "app", "show", str(n))


def ph_dual_view():
    for _ in range(10):
        g("luneo", "app", "dual", "on")
        g("luneo", "app", "swap")
        g("luneo", "app", "ratio", "0.3")
        g("luneo", "app", "ratio", "0.6")
        g("luneo", "app", "dual", "off")


def ph_window_states():
    ws = windows()
    for w in ws[:4]:
        i = str(w["id"])
        for cmd in ("float", "fullscreen", "maximize", "pseudo"):
            g("luneo-wm", "msg", cmd, i, "2")
            g("luneo-wm", "msg", cmd, i, "2")
    for w in ws:
        g("luneo-wm", "msg", "place", str(w["id"]), "1")


def ph_panel_modes():
    modes = ["all", "menu", "clipboard", "emoji", "network", "audio", "bluetooth", "setup", "keys", "themes", "music", "chats", "agents"]
    for _ in range(3):
        for m in modes:
            g("luneo", "panel", "show", m)
            time.sleep(0.15)
        g("luneo", "panel", "hide")


def ph_panel_toggle():
    for _ in range(40):
        g("luneo", "panel", "toggle")


def ph_search_typing():
    g("luneo", "panel", "show", "all")
    for q in ["kitty", "calc 17*23", "setup", "emoji heart", "files readme", "wifi", "theme", "zzzz nothing"]:
        mcp('keyboard:press {"keys": "ctrl+a"}', f'keyboard:type {{"text": "{q}"}}')
        time.sleep(0.3)
    g("luneo", "panel", "hide")


def ph_setup_walk():
    g("luneo", "panel", "show", "setup")
    time.sleep(0.5)
    mcp('keyboard:press {"keys": "Tab"}', *['keyboard:press {"keys": "Down"}'] * 35)
    g("luneo", "panel", "hide")


def ph_notifications():
    for i in range(60):
        g("luneo", "run", "notify.send", f"summary=Stress {i}", f"body=Body of notification {i} with some text", "app=stress")
    g("luneo", "run", "notify.list")
    g("luneo", "panel", "show", "all")
    time.sleep(1)
    g("luneo", "run", "notify.dismiss", "all=true")
    g("luneo", "panel", "hide")


def ph_osd():
    for i in range(80):
        g("luneo", "osd", "volume", str(i % 100))
    time.sleep(2.5)


def ph_items():
    for i in range(30):
        g("luneo", "run", "item.add", f"id=st{i}", f"title=Item {i}", "source=stress")
    g("luneo", "run", "item.clear")


def ph_screenshots():
    for _ in range(10):
        mcp('screen:capture {}')
    for _ in range(3):
        mcp('screen:ocr {}')


def ph_recording():
    g("luneo", "run", "capture.start", "mode=record", "target=monitor")
    time.sleep(8)
    g("luneo", "run", "capture.stop")
    time.sleep(2)


def ph_pip():
    ws = windows()
    for _ in range(5):
        for w in ws[:3]:
            g("luneo", "run", "window.pip", f"address=0x{w['id']:x}", "state=on")
        g("luneo", "app", "show", "8")
        time.sleep(1)
        for w in ws[:3]:
            g("luneo", "run", "window.pip", f"address=0x{w['id']:x}", "state=off")


def ph_pip_live():
    # Three live PiPs of busy clocks for 10 s: the cost of luneo-wm drawing them.
    for i in range(3):
        kitty(f"stclock{i}", "while :; do date +%T.%N; sleep 0.016; done")
    for w in windows("stclock"):
        g("luneo", "run", "window.pip", f"address=0x{w['id']:x}", "state=on")
    g("luneo", "app", "show", "1")
    time.sleep(10)
    for w in windows("stclock"):
        g("luneo", "run", "window.pip", f"address=0x{w['id']:x}", "state=off")
        g("luneo-wm", "msg", "close", str(w["id"]))


def ph_agents():
    # Eight fake Claude Code sessions whose state changes every 0.2 s for 10 s.
    sess = os.path.join(G, "claude/sessions")
    procs = [subprocess.Popen(["sleep", "60"]) for _ in range(8)]
    states = ["busy", "waiting", "shell", "idle"]
    now = lambda: int(time.time() * 1000)  # noqa: E731
    for step in range(50):
        for k, p in enumerate(procs):
            d = {"pid": p.pid, "cwd": f"/home/user/projects/demo{k}", "kind": "interactive", "status": states[(step + k) % 4],
                 "sessionId": f"stress-{k}", "updatedAt": now()}
            with open(os.path.join(sess, f"{p.pid}.json"), "w") as f:
                json.dump(d, f)
        time.sleep(0.2)
    g("luneo", "panel", "show", "agents")
    time.sleep(1)
    g("luneo", "panel", "hide")
    for p in procs:
        os.remove(os.path.join(sess, f"{p.pid}.json"))
        p.kill()
    time.sleep(1)


def ph_pointer():
    # The pointer over the frame's app list and the apps: hover repaints.
    moves = [f'mouse:move {{"x": {20 + (i * 37) % 220}, "y": {120 + (i * 53) % 600}, "global": true}}' for i in range(120)]
    mcp(*moves)


def ph_test_monitor():
    mcp('test_monitor:create {"action": "create"}', 'app:exec {"cmd": "kitty", "args": ["sh", "-c", "while :; do date +%T.%N; sleep 0.016; done"], "workspace": "LUNEO-TEST-1"}',
        'screen:wait {"seconds": 8}')


def ph_churn():
    # Open/close cycles: memory that is not given back shows here.
    for r in range(3):
        for i in range(6):
            kitty(f"stc{r}{i}")
        for w in windows("stc"):
            g("luneo-wm", "msg", "close", str(w["id"]))
        time.sleep(0.5)
    for _ in range(30):
        g("luneo", "panel", "show", "setup")
        g("luneo", "panel", "show", "emoji")
        g("luneo", "panel", "hide")


def ph_idle_end():
    time.sleep(25)


PHASES = [ph_idle, ph_open_apps, ph_switch_apps, ph_dual_view, ph_window_states, ph_panel_modes, ph_panel_toggle, ph_search_typing,
          ph_setup_walk, ph_notifications, ph_osd, ph_items, ph_screenshots, ph_recording, ph_pip, ph_pip_live, ph_agents, ph_pointer,
          ph_test_monitor, ph_churn, ph_idle_end]


def awake(stop):
    """Looks at the guest all the time: the host draws an output nobody watches once a second, and everything waits for it."""
    while not stop.wait(0.15):
        subprocess.run([GUEST, "shot", os.path.join(G, "awake.png")], capture_output=True)


def sgn(v):
    return '-' if v is None else f"{v:+}"


def main():
    args = sys.argv[1:]
    out = None
    if "--json" in args:
        i = args.index("--json")
        out = args[i + 1]
        del args[i:i + 2]
    if "--list" in args:
        print(" ".join(f.__name__[3:] for f in PHASES))
        return
    chosen = [f for f in PHASES if not args or f.__name__[3:] in args]
    mcp('app:exec {"cmd": "true"}')  # the guest grant for later calls
    rows = []
    global phase_name
    for f in chosen:
        phase_name = f.__name__[3:]
        p = pids()
        a = {k: sample(v) for k, v in p.items()}
        t0 = time.monotonic()
        stop = threading.Event()
        look = threading.Thread(target=awake, args=(stop,), daemon=True)
        if not phase_name.startswith("idle"):
            look.start()
        try:
            f()
        except Exception as e:  # noqa: BLE001
            print(f"  ! {phase_name}: {e}", file=sys.stderr)
        stop.set()
        time.sleep(1.5)
        wall = time.monotonic() - t0
        p2 = pids()
        b = {k: sample(v) for k, v in p2.items()}
        row = {"phase": phase_name, "wall_s": round(wall, 1), "restarted": p != p2}
        for k in ("luneod", "wm"):
            if a[k] and b[k] and p[k] == p2[k]:
                row[k] = {"cpu_s": round((b[k]["cpu"] - a[k]["cpu"]) / HZ, 2), "cpu_pct": round((b[k]["cpu"] - a[k]["cpu"]) / HZ / wall * 100, 1),
                          "ctxt_s": round((b[k]["ctxt"] - a[k]["ctxt"]) / wall), "pss_mb": round(b[k]["pss"] / 1024, 1),
                          "dpss_mb": round((b[k]["pss"] - a[k]["pss"]) / 1024, 1), "threads": b[k]["threads"], "fds": b[k]["fds"]}
        cs = [c for c in calls if c[0] == phase_name]
        if cs:
            ts = sorted(c[2] for c in cs)
            row["calls"] = len(cs)
            row["failed"] = sum(1 for c in cs if not c[3])
            row["call_ms_med"] = round(ts[len(ts) // 2] * 1000)
            row["call_ms_max"] = round(ts[-1] * 1000)
        rows.append(row)
        d, w = row.get("luneod", {}), row.get("wm", {})
        print(f"{phase_name:14} {wall:6.1f}s  luneod {d.get('cpu_pct', '-'):>5}% {d.get('ctxt_s', '-'):>5}/s pss {d.get('pss_mb', '-')} ({sgn(d.get('dpss_mb'))}) fds {d.get('fds', '-')}"
              f" | wm {w.get('cpu_pct', '-'):>5}% {w.get('ctxt_s', '-'):>5}/s pss {w.get('pss_mb', '-')} ({sgn(w.get('dpss_mb'))})"
              f" | calls {row.get('calls', 0)} fail {row.get('failed', 0)} med {row.get('call_ms_med', '-')} max {row.get('call_ms_max', '-')} ms"
              + ("  RESTARTED" if row["restarted"] else ""), flush=True)
    if out:
        with open(out, "w") as f:
            json.dump({"rows": rows, "calls": calls}, f, indent=1)


if __name__ == "__main__":
    main()
