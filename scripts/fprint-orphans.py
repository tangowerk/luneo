#!/usr/bin/env python3
"""Lists (or deletes) fingerprints stored on a match-on-chip reader (e.g. Goodix MOC).

Such readers keep their prints in the sensor: after a reinstall fprintd forgets them, but the
chip still refuses the same finger again as "already enrolled". Run as root (stops fprintd for
the moment, it starts again on demand):

  sudo scripts/fprint-orphans.py                         list what the chip holds
  sudo scripts/fprint-orphans.py --delete-before 2026-12-04
                                                         delete prints enrolled before that day
"""
import subprocess
import sys

import gi

gi.require_version("FPrint", "2.0")
from gi.repository import FPrint  # noqa: E402

if subprocess.run(["id", "-u"], capture_output=True, text=True).stdout.strip() != "0":
    sys.exit("run with sudo")
cutoff = None
if len(sys.argv) == 3 and sys.argv[1] == "--delete-before":
    cutoff = sys.argv[2]
elif len(sys.argv) != 1:
    sys.exit(__doc__)

subprocess.run(["systemctl", "stop", "fprintd"], check=False)
ctx = FPrint.Context()
devs = ctx.get_devices()
if not devs:
    sys.exit("no fingerprint reader")
dev = devs[0]
dev.open_sync()
try:
    if not dev.has_feature(FPrint.DeviceFeature.STORAGE):
        sys.exit(f"{dev.get_name()} keeps no prints on the chip: nothing to clean")
    prints = dev.list_prints_sync()
    print(f"{dev.get_name()}: {len(prints)} print(s) on the chip")
    for p in prints:
        d = p.get_enroll_date()
        day = f"{d.get_year():04}-{int(d.get_month()):02}-{d.get_day():02}" if d else "?"
        doomed = cutoff is not None and d is not None and day < cutoff
        print(f"  {day}  {p.get_finger().value_nick:22} {p.get_username() or '-':8} {p.get_description() or ''}"
              + ("  -> deleting" if doomed else ""))
        if doomed:
            dev.delete_print_sync(p)
finally:
    dev.close_sync()
