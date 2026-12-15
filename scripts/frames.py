#!/usr/bin/env python3
"""Frame analysis for recordings of flights and animations (B-131): finds frames that don't
belong (a stray picture, a jump) and colour steps, and builds contact sheets to look at.

  scripts/frames.py extract VIDEO DIR [--width 400]   all frames as PNGs (ffmpeg)
  scripts/frames.py odd DIR                           frames unlike both neighbours
  scripts/frames.py steps DIR [--box x,y,w,h ...]     mean colour per box, frames where it jumps
  scripts/frames.py sheet DIR OUT.png FIRST LAST [--cols 6]   numbered contact sheet

Record the guest from inside (true colours; the user's focus effect greys the guest window when
recorded from outside):
  scripts/wm-guest.sh run sh -c "luneo-rec --output LUNEO-1 --out /path/x.mp4 > /path/rec.log 2>&1 &"
  … the flight …
  scripts/wm-guest.sh run pkill -TERM -x luneo-rec
Needs ffmpeg, PIL and ImageMagick (montage). Keep recordings in a scratch dir and delete them.
"""
import argparse
import glob
import os
import subprocess
import sys

from PIL import Image, ImageChops, ImageStat


def frames(d):
    fs = sorted(glob.glob(os.path.join(d, "*.png")))
    if not fs:
        sys.exit(f"no frames in {d}")
    return fs


def extract(a):
    os.makedirs(a.dir, exist_ok=True)
    subprocess.run(["ffmpeg", "-v", "quiet", "-i", a.video, "-vf", f"scale={a.width}:-1", os.path.join(a.dir, "%04d.png")], check=True)
    print(len(frames(a.dir)), "frames")


def diff(p, q):
    return ImageStat.Stat(ImageChops.difference(p, q)).mean[0]


def odd(a):
    fs = frames(a.dir)
    im = [Image.open(f).convert("L") for f in fs]
    found = 0
    for i in range(1, len(im) - 1):
        x, y, z = diff(im[i - 1], im[i]), diff(im[i], im[i + 1]), diff(im[i - 1], im[i + 1])
        # Far from both neighbours while they are close to each other: a frame that doesn't belong.
        if min(x, y) > 2 * z + 1.5:
            found += 1
            print(f"{i + 1:4d}  prev {x:6.2f}  next {y:6.2f}  prev-next {z:6.2f}  <<< odd")
    print(found, "odd frames")


def steps(a):
    fs = frames(a.dir)
    w, h = Image.open(fs[0]).size
    boxes = [tuple(int(v) for v in b.split(",")) for b in a.box] or [(0, 0, max(w // 13, 1), h), (w - max(w // 13, 1), 0, max(w // 13, 1), h)]
    prev = None
    for i, f in enumerate(fs):
        im = Image.open(f).convert("RGB")
        vals = []
        for x, y, bw, bh in boxes:
            vals += [round(v, 1) for v in ImageStat.Stat(im.crop((x, y, x + bw, y + bh))).mean]
        if prev is not None:
            d = max(abs(p - q) for p, q in zip(vals, prev))
            if d > a.min:
                print(f"{i + 1:4d}  {vals}  step {d:.1f}")
        prev = vals


def sheet(a):
    fs = frames(a.dir)[a.first - 1 : a.last]
    subprocess.run(["magick", "montage", "-label", "%f", *fs, "-tile", f"{a.cols}x", "-geometry", "+2+2", a.out], check=True)
    print(a.out)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("extract")
    p.add_argument("video")
    p.add_argument("dir")
    p.add_argument("--width", type=int, default=400)
    p.set_defaults(fn=extract)
    p = sub.add_parser("odd")
    p.add_argument("dir")
    p.set_defaults(fn=odd)
    p = sub.add_parser("steps")
    p.add_argument("dir")
    p.add_argument("--box", action="append", default=[], help="x,y,w,h in frame pixels (default: left and right edge strips)")
    p.add_argument("--min", type=float, default=2.0, help="smallest step reported")
    p.set_defaults(fn=steps)
    p = sub.add_parser("sheet")
    p.add_argument("dir")
    p.add_argument("out")
    p.add_argument("first", type=int)
    p.add_argument("last", type=int)
    p.add_argument("--cols", type=int, default=6)
    p.set_defaults(fn=sheet)
    a = ap.parse_args()
    a.fn(a)


if __name__ == "__main__":
    main()
