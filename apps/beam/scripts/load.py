#!/usr/bin/env python3
"""Starts a kernel on a running receiver over the UART and prints its log.

scripts/load.py [--device /dev/ttyUSB0] [--seconds 10] [--log FILE] [--no-load] [KERNEL]
"""
import argparse
import os
import pathlib
import select
import sys
import termios
import time
import zlib

ROOT = pathlib.Path(__file__).resolve().parent.parent
MAGIC = b"LB-LOAD\n"

p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
p.add_argument("--device", default="/dev/ttyUSB0")
p.add_argument("--seconds", type=float, default=10, help="how long to print the log")
p.add_argument("--log", help="also write the log to this file")
p.add_argument("--no-load", action="store_true", help="only print the log")
p.add_argument("kernel", nargs="?", default=ROOT / "target/kernel8.img")
a = p.parse_args()

fd = os.open(a.device, os.O_RDWR | os.O_NOCTTY)
t = termios.tcgetattr(fd)
t[0] = t[1] = t[3] = 0
t[2] = termios.CS8 | termios.CREAD | termios.CLOCAL
t[4] = t[5] = termios.B115200
t[6][termios.VMIN], t[6][termios.VTIME] = 0, 0
termios.tcsetattr(fd, termios.TCSAFLUSH, t)


def read(until, seconds):
    """Reads until the text or the time is over."""
    got, end = b"", time.monotonic() + seconds
    while (left := end - time.monotonic()) > 0 and not (until and until in got):
        if select.select([fd], [], [], left)[0]:
            got += os.read(fd, 4096)
    return got


if not a.no_load:
    kernel = pathlib.Path(a.kernel).read_bytes()
    for _ in range(5):
        os.write(fd, MAGIC)
        if b"LOAD?" in read(b"LOAD?", 1):
            break
    else:
        sys.exit("no answer: no kernel with a loader is running")
    data = len(kernel).to_bytes(4, "little") + zlib.crc32(kernel).to_bytes(4, "little") + kernel
    while data:
        data = data[os.write(fd, data[:4096]):]
    answer = read(b"LOAD OK", 3)
    if b"LOAD OK" not in answer:
        sys.exit(f"loading failed: {answer!r}")
log = open(a.log, "wb", buffering=0) if a.log else None
end = time.monotonic() + a.seconds
while time.monotonic() < end:
    text = read(None, 0.2)
    sys.stdout.write(text.decode(errors="replace").replace("\r", ""))
    sys.stdout.flush()
    if log:
        log.write(text)
