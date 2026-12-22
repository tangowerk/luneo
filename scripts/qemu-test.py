#!/usr/bin/env python3
"""Boots the kernel in QEMU's Raspberry Pi 4, checks the UART log and the test pattern, then sends pictures to it.

The picture is kept in target/qemu.ppm. QEMU has no HDMI or DPI timing: this proves nothing about the signal.
"""
import json
import os
import pathlib
import random
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import threading
import time

ROOT = pathlib.Path(__file__).resolve().parent.parent
TIMEOUT = 6


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


PORT = free_port()


def run(name, features, until, after=None):
    """Builds, boots, waits until the log has `until`, calls after(qmp, wait), returns the log."""
    subprocess.run([ROOT / "scripts/build.sh", *features], check=True, stdout=subprocess.DEVNULL)
    with tempfile.TemporaryDirectory() as tmp:
        qmp_path = f"{tmp}/qmp"
        qemu = subprocess.Popen(
            ["qemu-system-aarch64", "-M", "raspi4b", "-kernel", ROOT / "target/kernel8.img", "-display", "none",
             "-serial", "stdio", "-nic", f"user,hostfwd=udp:127.0.0.1:{PORT}-:24198,hostfwd=tcp:127.0.0.1:{PORT}-:24198", "-qmp", f"unix:{qmp_path},server=on,wait=off"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        log = bytearray()

        def read():
            while chunk := qemu.stdout.read1():
                log.extend(chunk)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            def wait(text):
                end = time.monotonic() + TIMEOUT
                while text.encode() not in log and qemu.poll() is None and time.monotonic() < end:
                    time.sleep(0.02)
                return text.encode() in log

            if wait(until) and after:
                after(qmp_path, wait)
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


def check_pattern():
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


def send(*args):
    time.sleep(1.2)  # until then the display belongs to the sender before
    # Paced: QEMU's user network drops the bursts of whole frames.
    subprocess.run([ROOT / "target/release/examples/send", f"127.0.0.1:{PORT}", "--fps", "8", "--seconds", "1", "--mbit", "100", *args],
                   check=True)


def pictures(qmp_path, wait):
    screenshot(qmp_path)
    check_pattern()
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    # Noise can't be compressed, the gradient can: both encodings get used.
    noise = random.Random(1).randbytes(720 * 200 * 3)
    data = noise + bytes(c for y in range(280) for x in range(720) for c in (x * 255 // 719, y * 255 // 279, 128))
    sent = ROOT / "target/sent.ppm"
    sent.write_bytes(b"P6\n720 480\n255\n" + data)
    send("--ppm", sent)
    time.sleep(0.3)
    screenshot(qmp_path)
    assert (ROOT / "target/qemu.ppm").read_bytes() == sent.read_bytes(), "received picture differs"
    send("--ppm", sent, "--rgb565", "--raw")
    time.sleep(0.3)
    screenshot(qmp_path)
    got = (ROOT / "target/qemu.ppm").read_bytes()[15:]
    assert got != data, "still the picture before"
    assert all(abs(a - b) < 8 for a, b in zip(got, data, strict=True)), "received RGB565 picture differs"
    # Packets that make no sense must not hurt.
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        for i in range(200):
            junk = random.Random(i).randbytes(i * 7)
            s.sendto(junk if i % 2 else b"LB\0\1" + junk, ("127.0.0.1", PORT))
    time.sleep(1.2)  # until then the display belongs to the sender before
    out = subprocess.run([ROOT / "target/release/examples/send", f"127.0.0.1:{PORT}", "--lock", "--seconds", "1"],
                         check=True, stdout=subprocess.PIPE, text=True).stdout
    print(out)
    assert "timeouts 0" in out, "no vsync reports"
    time.sleep(1.2)
    screenshot(qmp_path)


def reload_after_fault():
    """The crashed kernel takes the normal one over the UART, and that one gets an address."""
    qemu = subprocess.Popen(["qemu-system-aarch64", "-M", "raspi4b", "-kernel", ROOT / "target/kernel8.img",
                             "-display", "none", "-serial", "pty", "-nic", "user"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    try:
        device = re.search(r"/dev/pts/\d+", qemu.stdout.readline())[0]
        time.sleep(1)
        log = subprocess.run([ROOT / "scripts/load.py", "--device", device, "--seconds", "3", ROOT / "target/reload.img"],
                             stdout=subprocess.PIPE, text=True, timeout=30).stdout
    finally:
        qemu.kill()
        qemu.wait()
    print(f"--- reload\n{log.strip()}")
    assert "address 10.0.2.15/24" in log and "EXCEPTION" not in log, "reload failed"


def update(action, key, kernel=ROOT / "target/kernel8.img"):
    r = subprocess.run([ROOT / "target/release/beam-update", action, "--key", key, "--kernel", kernel, f"127.0.0.1:{PORT}"],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=20)
    print("update:", r.stdout.strip())
    return r.stdout


def updates(_, wait):
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    assert "wrong signature" in update("run", ROOT / "target/other.key")
    with socket.create_connection(("127.0.0.1", PORT)) as s:
        s.sendall(b"\xff" * 5000)
        assert b"too large" in s.recv(100)
    with socket.create_connection(("127.0.0.1", PORT)) as s:
        s.sendall(b"\x00\x10\x00\x00" + b"x" * 100)  # cut off
    time.sleep(0.2)
    assert update("run", ROOT / "target/test.key").startswith("OK")
    assert wait("starting the update"), "update not started"
    time.sleep(1.5)


def test_key(name):
    for file in (f"{name}.key", f"{name}.pub"):
        (ROOT / "target" / file).unlink(missing_ok=True)
    subprocess.run([ROOT / "target/release/beam-update", "keygen", ROOT / f"target/{name}.key", ROOT / f"target/{name}.pub"],
                   check=True)


subprocess.run(["cargo", "build", "--quiet", "--release", "--bins", "--example", "send"], cwd=ROOT, check=True)
test_key("other")
test_key("test")
os.environ["LUNEO_BEAM_UPDATE_PUB"] = str(ROOT / "target/test.pub")
log = run("update", [], "ready", updates)
assert log.count("address 10.0.2.15/24") == 2 and "PANIC" not in log and "EXCEPTION" not in log, "no restart"
log = run("boot", [], "up 1 s", pictures)
assert "EL1" in log and "EXCEPTION" not in log and "PANIC" not in log
assert "picture: " in log and "vsync from a timer" in log
shutil.copy(ROOT / "target/kernel8.img", ROOT / "target/reload.img")
log = run("fault report", ["--features", "fault-test"], "far ")
assert "EXCEPTION sync" in log and "far 0x100000000" in log
reload_after_fault()
del os.environ["LUNEO_BEAM_UPDATE_PUB"]
subprocess.run([ROOT / "scripts/build.sh"], check=True, stdout=subprocess.DEVNULL)  # leave the normal kernel
print("OK")
