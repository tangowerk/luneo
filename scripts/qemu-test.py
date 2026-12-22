#!/usr/bin/env python3
"""Boots the kernel in QEMU's Raspberry Pi 4 and checks the UART log and the picture.

The picture is kept in target/qemu.ppm. QEMU has no HDMI or DPI timing: this proves nothing about the signal.
"""
import json
import pathlib
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
TIMEOUT = 15


def run(name, features, until, after=None):
    """Builds, boots, waits until the log has `until`, calls after(qmp), returns the log."""
    subprocess.run([ROOT / "scripts/build.sh", *features], check=True, stdout=subprocess.DEVNULL)
    with tempfile.TemporaryDirectory() as tmp:
        qmp_path = f"{tmp}/qmp"
        qemu = subprocess.Popen(
            ["qemu-system-aarch64", "-M", "raspi4b", "-kernel", ROOT / "target/kernel8.img", "-display", "none",
             "-serial", "stdio", "-qmp", f"unix:{qmp_path},server=on,wait=off"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        log = bytearray()

        def read():
            while chunk := qemu.stdout.read1():
                log.extend(chunk)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            end = time.monotonic() + TIMEOUT
            while until.encode() not in log and qemu.poll() is None and time.monotonic() < end:
                time.sleep(0.02)
            if until.encode() in log and after:
                after(qmp_path)
        finally:
            qemu.kill()
            qemu.wait()
            reader.join()
    text = log.decode(errors="replace").replace("\r", "")
    print(f"--- {name}\n{text.strip()}")
    if until not in text:
        sys.exit(f"FAILED {name}: no {until!r} within {TIMEOUT} s")
    return text


def screenshot(qmp_path):
    path = ROOT / "target/qemu.ppm"
    path.unlink(missing_ok=True)
    with socket.socket(socket.AF_UNIX) as s:
        s.settimeout(TIMEOUT)
        s.connect(qmp_path)
        f = s.makefile("rw")
        f.readline()
        for command in ({"execute": "qmp_capabilities"},
                        {"execute": "screendump", "arguments": {"filename": str(path)}}):
            f.write(json.dumps(command) + "\n")
            f.flush()
            while "return" not in (answer := json.loads(f.readline())):
                if "error" in answer:
                    sys.exit(f"FAILED {command['execute']}: {answer['error']}")


def check_picture():
    magic, size, depth, data = (ROOT / "target/qemu.ppm").read_bytes().split(b"\n", 3)
    assert (magic, size, depth) == (b"P6", b"720 480", b"255"), (magic, size, depth)
    white, black = (255, 255, 255), (0, 0, 0)
    expected = {(0, 0): white, (719, 479): white, (0, 200): white, (719, 200): white,
                (135, 100): (255, 255, 0), (225, 100): (0, 255, 255), (315, 100): (0, 255, 0),
                (405, 100): (255, 0, 255), (495, 100): (255, 0, 0), (585, 100): (0, 0, 255), (675, 100): black,
                (360, 350): (128, 128, 128), (100, 450): black, (101, 450): white,
                (500, 450): black, (500, 451): white}
    for (x, y), want in expected.items():
        at = (y * 720 + x) * 3
        got = tuple(data[at:at + 3])
        assert got == want, f"pixel {x},{y} is {got}, not {want}"


log = run("boot", [], "up 1 s", screenshot)
assert "EL1" in log and "EXCEPTION" not in log and "PANIC" not in log
check_picture()
log = run("fault report", ["--features", "fault-test"], "far ")
assert "EXCEPTION sync" in log and "far 0x100000000" in log
subprocess.run([ROOT / "scripts/build.sh"], check=True, stdout=subprocess.DEVNULL)  # leave the normal kernel
print("OK")
