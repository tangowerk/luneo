#!/usr/bin/env python3
"""Boots the kernel in QEMU's Raspberry Pi 4, checks the UART log and the test pattern, then sends pictures to it.

Arguments: names of single tests, e.g. pictures modes. The picture is kept in target/qemu.ppm. QEMU has no HDMI or DPI timing: this proves nothing about the signal.
"""
import concurrent.futures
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
import traceback

ROOT = pathlib.Path(__file__).resolve().parent.parent
TIMEOUT = 6


def free_port():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        s.bind(("127.0.0.1", 0))
        return s.getsockname()[1]


def build(name, features=""):
    """Every variant is a file of its own, so that the tests can run at the same time."""
    subprocess.run([ROOT / "scripts/build.sh", *(["--features", features] if features else [])], check=True,
                   stdout=subprocess.DEVNULL)
    shutil.copy(ROOT / "target/kernel8.img", ROOT / f"target/test-{name}.img")


def run(name, kernel, until, after=None, extra=(), network=True):
    """Boots target/test-KERNEL.img, waits until the log has `until`, calls after(qmp, wait, port), returns the log."""
    port = free_port()
    with tempfile.TemporaryDirectory() as tmp:
        qmp_path = f"{tmp}/qmp"
        qemu = subprocess.Popen(
            ["qemu-system-aarch64", "-M", "raspi4b", "-kernel", ROOT / f"target/test-{kernel}.img", "-display", "none",
             "-serial", "stdio", "-qmp", f"unix:{qmp_path},server=on,wait=off", *extra, "-nic",
             f"user,hostfwd=udp:127.0.0.1:{port}-:24198,hostfwd=tcp:127.0.0.1:{port}-:24198" if network else "none"],
            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        log = bytearray()

        def read():
            while chunk := qemu.stdout.read1():
                log.extend(chunk)

        reader = threading.Thread(target=read, daemon=True)
        reader.start()
        try:
            def wait(text, count=1, timeout=TIMEOUT):
                end = time.monotonic() + timeout
                while log.count(text.encode()) < count and qemu.poll() is None and time.monotonic() < end:
                    time.sleep(0.02)
                return log.count(text.encode()) >= count

            if wait(until) and after:
                after(qmp_path, wait, port)
        finally:
            qemu.kill()
            qemu.wait()
            reader.join()
            text = log.decode(errors="replace").replace("\r", "")
            print(f"--- {name}\n{text.strip()}")
    if until not in text:
        raise AssertionError(f"FAILED {name}: no {until!r} within {TIMEOUT} s")
    return text


def screenshot(qmp_path, name="qemu"):
    path = ROOT / f"target/{name}.ppm"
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
                    raise AssertionError(f"FAILED {command['execute']}: {answer['error']}")


def shows(qmp_path, name, sent):
    """Whether exactly this picture appears; on a busy computer QEMU needs a while for the last packets."""
    end = time.monotonic() + 3
    while time.monotonic() < end:
        time.sleep(0.1)
        screenshot(qmp_path, name)
        if (ROOT / f"target/{name}.ppm").read_bytes() == sent.read_bytes():
            return True
    return False


FONT = (ROOT / "crates/kernel/src/font8x8.bin").read_bytes()


def status_text(name):
    """Reads the status screen with its own font; it wanders, so its place is searched."""
    _, size, _, data = (ROOT / f"target/{name}.ppm").read_bytes().split(b"\n", 3)
    width, height = map(int, size.split())
    sx, sy = max(width // 320, 1), max(height // 240, 1)
    glyphs = {FONT[i * 8:i * 8 + 8]: chr(32 + i) for i in range(95)}
    lit = [[data[(y * width + x) * 3 + 1] > 0 for x in range(0, width)] for y in range(height)]
    first = next((y for y in range(height) if any(lit[y])), None)
    if first is None:
        return ""
    # The title begins with an l, whose first column is empty.
    left = min(x for y in range(first, first + 7 * sy) for x in range(width) if lit[y][x])

    def read(x0, y0):
        rows = []
        for row in range(13):
            text = ""
            for column in range(26):
                bits = bytes(sum(1 << i for i in range(8) if y0 + (row * 11 + y) * sy < height
                                 and x0 + (column * 8 + i) * sx < width and lit[y0 + (row * 11 + y) * sy][x0 + (column * 8 + i) * sx])
                             for y in range(8))
                text += glyphs.get(bits, "?")
            rows.append(text.rstrip())
        return "\n".join(rows)

    return next((t for shift in range(8) if left >= shift * sx and (t := read(left - shift * sx, first)).startswith("luneo-beam")), "")


def shows_status(qmp_path, name, *words):
    """Waits until the status screen has all these words."""
    end = time.monotonic() + 12
    text = ""
    while time.monotonic() < end:
        time.sleep(0.2)
        screenshot(qmp_path, name)
        text = status_text(name)
        if text and all(w in text for w in words):
            print(f"--- status screen\n{text}")
            return
    raise AssertionError(f"status screen without {words}:\n{text}")


def check_pattern(name):
    magic, size, depth, data = (ROOT / f"target/{name}.ppm").read_bytes().split(b"\n", 3)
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


def send(port, *args):
    time.sleep(1.2)  # until then the display belongs to the sender before
    # Paced: QEMU's user network drops the bursts of whole frames.
    subprocess.run([ROOT / "target/release/examples/send", f"127.0.0.1:{port}", "--fps", "8", "--seconds", "1", "--mbit", "100", *args],
                   check=True)


def pictures(qmp_path, wait, port):
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    shows_status(qmp_path, "qemu", "Ready, waiting for luneo", "Address  10.0.2.15", "Port     24198", "Link     1000 Mbit/s", "Mode     480p60",
                 "Last     nobody yet", "Running  0d 00:00:")
    # Noise can't be compressed, the gradient can: both encodings get used.
    noise = random.Random(1).randbytes(720 * 200 * 3)
    data = noise + bytes(c for y in range(280) for x in range(720) for c in (x * 255 // 719, y * 255 // 279, 128))
    sent = ROOT / "target/sent.ppm"
    sent.write_bytes(b"P6\n720 480\n255\n" + data)
    send(port, "--ppm", sent)
    assert shows(qmp_path, "qemu", sent), "received picture differs"
    send(port, "--ppm", sent, "--rgb565", "--raw")
    time.sleep(0.3)
    screenshot(qmp_path)
    got = (ROOT / "target/qemu.ppm").read_bytes()[15:]
    assert got != data, "still the picture before"
    assert all(abs(a - b) < 8 for a, b in zip(got, data, strict=True)), "received RGB565 picture differs"
    # Packets that make no sense must not hurt.
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as s:
        for i in range(200):
            junk = random.Random(i).randbytes(i * 7)
            s.sendto(junk if i % 2 else b"LB\0\1" + junk, ("127.0.0.1", port))
    time.sleep(1.2)  # until then the display belongs to the sender before
    out = subprocess.run([ROOT / "target/release/examples/send", f"127.0.0.1:{port}", "--lock", "--seconds", "1", "--tone"],
                         check=True, stdout=subprocess.PIPE, text=True).stdout
    print(out)
    assert "timeouts 0" in out, "no vsync reports"
    assert re.search(r"audio: at sample \d{4,}, \d+ missing", out), "no sound"
    time.sleep(1.2)
    screenshot(qmp_path)


def dithered(pixels, width, interlaced):
    """What the receiver makes of a picture for the 6 bits of SCART, before the lower 2 are cut off."""
    out = bytearray(pixels)
    for i, value in enumerate(pixels):
        x, y = i // 3 % width, i // 3 // width
        threshold = ((0, 2), (3, 1))[(y // 2 if interlaced else y) % 2][x % 2]
        out[i] = min(255, value + (threshold if i % 3 == 1 else 3 - threshold))
    return bytes(out)


def switch_modes(qmp_path, wait, port):
    """Every mode, the first one again at the end: the picture has the new size and arrives whole."""
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    for mode, width, height in (("576p50", 720, 576), ("720p50", 1280, 720), ("720p60", 1280, 720), ("240p60", 720, 240),
                                ("576i50", 720, 576), ("240p60-256", 256, 240), ("480p60", 720, 480)):
        sent = ROOT / f"target/sent-{mode}.ppm"
        pixels = bytes(c for y in range(height) for x in range(width) for c in (x * 255 // width, y * 255 // height, x & 255))
        sent.write_bytes(b"P6\n%d %d\n255\n" % (width, height) + pixels)
        if mode in ("240p60", "576i50", "240p60-256"):
            pixels = dithered(pixels, width, interlaced=mode == "576i50")
        want = ROOT / f"target/want-{mode}.ppm"
        want.write_bytes(b"P6\n%d %d\n255\n" % (width, height) + pixels)
        send(port, "--mode", mode, "--ppm", sent, "--seconds", "0.25")
        assert shows(qmp_path, "qemu-modes", want), f"received picture differs in {mode}"
        if mode == "240p60-256":
            # The sender is gone: the status comes back, in the smallest mode too.
            shows_status(qmp_path, "qemu-modes", "Mode     240p60-256", "Last     10.0.2.2")


def reload_after_fault():
    """The crashed kernel takes the normal one over the UART, and that one gets an address."""
    qemu = subprocess.Popen(["qemu-system-aarch64", "-M", "raspi4b", "-kernel", ROOT / "target/test-fault.img",
                             "-display", "none", "-serial", "pty", "-nic", "user"],
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
    try:
        device = re.search(r"/dev/pts/\d+", qemu.stdout.readline())[0]
        time.sleep(1)
        log = subprocess.run([ROOT / "scripts/load.py", "--device", device, "--seconds", "3", ROOT / "target/test-normal.img"],
                             stdout=subprocess.PIPE, text=True, timeout=30).stdout
    finally:
        qemu.kill()
        qemu.wait()
    print(f"--- reload\n{log.strip()}")
    assert "address 10.0.2.15/24" in log and "EXCEPTION" not in log, "reload failed"


def update(port, action, key, kernel, *args):
    r = subprocess.run([ROOT / "target/release/beam-update", action, "--key", key, "--kernel", ROOT / f"target/test-{kernel}.img",
                        "--no-wait", *args, f"127.0.0.1:{port}"],
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, timeout=20)
    print("update:", r.stdout.strip())
    return r.stdout


def updates(_, wait, port):
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    assert "wrong signature" in update(port, "run", ROOT / "target/other.key", "normal")
    with socket.create_connection(("127.0.0.1", port)) as s:
        s.sendall(b"\xfe" * 5000)
        assert b"too large" in s.recv(100)
    with socket.create_connection(("127.0.0.1", port)) as s:
        s.sendall(b"\x00\x10\x00\x00" + b"x" * 100)  # cut off
    time.sleep(0.2)
    assert update(port, "run", ROOT / "target/test.key", "normal").startswith("OK")
    assert wait("starting the update"), "update not started"
    time.sleep(1.5)
    # The log of both starts, whole although it is longer than the TCP buffer.
    log = subprocess.run([ROOT / "target/release/beam-update", "log", f"127.0.0.1:{port}"], stdout=subprocess.PIPE, text=True,
                         check=True, timeout=10).stdout
    before, now = log.split("--- this start\n")
    assert before.startswith("--- the start before\n\nluneo-beam ") and "update refused: wrong signature" in before, log
    assert before.rstrip().endswith("starting the update") and "started from Ram" in now, log


CARD = ROOT / "target/test-sdcard.img"
CARD_FILES = f"{CARD}@@1048576"
SD = ("-drive", f"if=sd,format=raw,file={CARD}")


def make_card():
    CARD.unlink(missing_ok=True)
    with CARD.open("wb") as f:
        f.truncate(64 << 20)
    subprocess.run(["sfdisk", "--quiet", "--label", "dos", CARD], input=b"start=2048, type=c, bootable", check=True)
    subprocess.run(["mkfs.fat", "-F", "32", "-s", "1", "--offset", "2048", CARD, str((131072 - 2048) // 2)], check=True,
                   stdout=subprocess.DEVNULL)
    subprocess.run(["mcopy", "-i", CARD_FILES, ROOT / "boot/config.txt", ROOT / "target/kernel8.img", "::"], check=True)


def card_file(name):
    return subprocess.run(["mtype", "-i", CARD_FILES, f"::{name}"], check=True, stdout=subprocess.PIPE).stdout


def check_card():
    with tempfile.NamedTemporaryFile() as f:
        f.write(CARD.read_bytes()[1 << 20:])
        f.flush()
        r = subprocess.run(["fsck.fat", "-n", f.name], stdout=subprocess.PIPE, text=True)
        # embedded-sdmmc 0.10 counts one freed cluster too few when it empties a file: only a hint, nothing is lost.
        hint = ("Free cluster summary wrong", "  Auto-correcting.", "Leaving filesystem unchanged.")
        rest = [line for line in r.stdout.splitlines()[1:-1] if line and not line.startswith(hint)]
        assert not rest, r.stdout


def device_tree(trial, built):
    """What the firmware tells the kernel about the boot, as far as the kernel looks."""
    path = ROOT / f"target/test-{trial}-{built}.dtb"
    tree = f"""/dts-v1/; / {{ #address-cells = <2>; #size-cells = <1>; compatible = "raspberrypi,4-model-b";
        chosen {{ bootloader {{ partition = <1>; build-timestamp = <{built}>; tryboot = <{trial}>; }}; }}; }};"""
    subprocess.run(["dtc", "-q", "-O", "dtb", "-o", path], input=tree.encode(), check=True)
    return ("-dtb", path)


def install(_, wait, port):
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    update(port, "install", ROOT / "target/test.key", "card")
    assert wait("written to the card"), "not installed"


def installs():
    """Update on the card, trial that passes, second update back into the first place, trial that fails."""
    make_card()
    before = card_file("config.txt")
    kernel = (ROOT / "target/test-card.img").read_bytes()
    run("install", "card", "ready", install, SD)
    check_card()
    assert card_file("config.txt") == before, "permanent without a trial"
    assert card_file("kernelb.img") == kernel and b"kernel=kernelb.img" in card_file("tryboot.txt")
    trial = (*SD, *device_tree(1, 1700000000))
    def too_old(_, wait, port):
        assert wait("address 10.0.2.15/24"), "no address from DHCP"
        # Also after a start from RAM, which has to hand on what the firmware said.
        for _ in range(2):
            assert "too old" in update(port, "install", ROOT / "target/test.key", "card")
            assert update(port, "run", ROOT / "target/test.key", "card").startswith("OK")
            time.sleep(1.5)

    content = CARD.read_bytes()
    log = run("old bootloader", "card", "started from Card", too_old, (*SD, *device_tree(0, 1599135103)))
    assert "started from Ram, bootloader 1599135103" in log
    assert CARD.read_bytes() == content, "written to the card although it can't be tried"
    log = run("trial", "card", "started from Trial", lambda _, wait, port: wait("is permanent"), trial)
    assert "trial passed" in log
    check_card()
    assert b"kernel=kernelb.img" in card_file("config.txt"), "trial not made permanent"
    assert len(card_file("config.txt")) <= 512
    run("install again", "card", "ready", install, SD)
    check_card()
    assert b"kernel=kernel8.img" in card_file("tryboot.txt") and b"kernel=kernelb.img" in card_file("config.txt")
    log = run("trial without network", "short-trial", "started from Trial",
              lambda _, wait, port: wait("going back") and wait("luneo-beam 0", 2), trial, network=False)
    assert "going back" in log and log.count("luneo-beam 0") >= 2, "no restart after a failed trial"
    assert b"kernel=kernelb.img" in card_file("config.txt"), "failed trial became permanent"
    start_modes()


def start_mode(_, wait, port):
    assert wait("address 10.0.2.15/24"), "no address from DHCP"
    update(port, "install", ROOT / "target/test.key", "card", "--start", "576i50")
    assert wait("written to the card"), "not installed"


def start_modes():
    """The start mode changes with an install: on trial first, then for good, and a kernel without one stays at 480p60."""
    trial = (*SD, *device_tree(1, 1700000000))
    log = run("set start mode", "card", "ready", start_mode, SD)
    assert "start mode" not in log
    assert b"# start 576i50" in card_file("tryboot.txt") and b"# start" not in card_file("config.txt")
    log = run("start mode on trial", "card", "started from Trial", lambda _, wait, port: wait("is permanent"), trial)
    assert "start mode 576i50 after" in log and b"# start 576i50" in card_file("config.txt")
    check_card()

    def picture(qmp_path, wait, port):
        assert wait("address 10.0.2.15/24"), "no address from DHCP"
        screenshot(qmp_path, "qemu-start")
        magic, size, _, data = (ROOT / "target/qemu-start.ppm").read_bytes().split(b"\n", 3)
        assert size == b"720 576", size
        for x, y, want in ((0, 0, b"\xff\xff\xff"), (719, 575, b"\xff\xff\xff"), (495, 100, b"\xff\0\0")):
            assert data[(y * 720 + x) * 3:][:3] == want, (x, y)

    log = run("start mode from the card", "card", "ready", picture, SD)
    assert "start mode 576i50 after" in log and "PANIC" not in log and "EXCEPTION" not in log


def test_key(name):
    for file in (f"{name}.key", f"{name}.pub"):
        (ROOT / "target" / file).unlink(missing_ok=True)
    subprocess.run([ROOT / "target/release/beam-update", "keygen", ROOT / f"target/{name}.key", ROOT / f"target/{name}.pub"],
                   check=True)


subprocess.run(["cargo", "build", "--quiet", "--release", "--bins", "--example", "send"], cwd=ROOT, check=True)
test_key("other")
test_key("test")
os.environ["LUNEO_BEAM_UPDATE_PUB"] = str(ROOT / "target/test.pub")
build("normal")
build("card", "qemu-card")
build("short-trial", "qemu-card,short-trial")
build("fault", "fault-test")


def test_updates():
    log = run("update", "normal", "ready", updates)
    assert log.count("address 10.0.2.15/24") == 2 and "PANIC" not in log and "EXCEPTION" not in log, "no restart"
    assert "started from Ram" in log


def test_pictures():
    log = run("boot", "normal", "up 1 s", pictures)
    assert "EL1" in log and "EXCEPTION" not in log and "PANIC" not in log
    assert "picture: " in log and "vsync from a timer" in log


def test_modes():
    log = run("modes", "normal", "ready", switch_modes)
    assert "PANIC" not in log and "EXCEPTION" not in log
    assert re.findall(r"^mode (\S+) after", log, re.M) == ["576p50", "720p50", "720p60", "240p60", "576i50", "240p60-256", "480p60"]


def test_crash_restarts():
    """Without a loader on the UART the device restarts after 10 s, and the log tells why."""
    log = run("restart after a crash", "fault", "far ", lambda _, wait, port: wait("luneo-beam 0.1.0", count=2, timeout=14))
    assert log.count("luneo-beam 0.1.0") == 2, "no restart after a crash"


def test_fault():
    def pattern(qmp_path, _wait, _port):
        screenshot(qmp_path, "qemu-fault")
        check_pattern("qemu-fault")

    log = run("fault report", "fault", "far ", pattern)
    assert "EXCEPTION sync" in log and "far 0x100000000" in log
    reload_after_fault()


TESTS = (test_updates, installs, test_pictures, test_modes, test_crash_restarts, test_fault)

with concurrent.futures.ThreadPoolExecutor() as pool:
    tests = [pool.submit(test) for test in TESTS if not sys.argv[1:] or test.__name__.removeprefix("test_") in sys.argv[1:]]
failed = [test.exception() for test in tests if test.exception()]
del os.environ["LUNEO_BEAM_UPDATE_PUB"]
subprocess.run([ROOT / "scripts/build.sh"], check=True, stdout=subprocess.DEVNULL)  # leave the normal kernel
for e in failed:
    traceback.print_exception(e)
if failed:
    sys.exit(f"{len(failed)} FAILED")
print("OK")
