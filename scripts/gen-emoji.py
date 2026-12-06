#!/usr/bin/env python3
"""Builds assets/emoji/emoji.tsv from Unicode's emoji-test.txt and CLDR annotations (en, de).

Usage: scripts/gen-emoji.py <src-dir> [font]
  <src-dir> holds emoji-test.txt (https://unicode.org/Public/emoji/latest/emoji-test.txt) and
  annotations-{en,de}.json / annotationsDerived-{en,de}.json from unicode-org/cldr-json
  (cldr-annotations-full, cldr-annotations-derived-full).
  [font] (optional, needs fontTools): drops emoji versions the font doesn't cover completely.

Output lines: emoji TAB name TAB group TAB keywords (space separated, en + de) TAB German name
TAB skin tone variants (five, light to dark, space separated; empty without) TAB German keywords
TAB English keywords (both to tell a German search from an English one). Readers that know only the first four columns keep
working. Skin tone variants are no rows of their own: only uniform tones (all people the same
tone) are kept, as the base emoji's variants.
"""
import json
import re
import sys
from pathlib import Path

src = Path(sys.argv[1])
font = sys.argv[2] if len(sys.argv) > 2 else None
out = Path(__file__).resolve().parent.parent / "assets/emoji/emoji.tsv"


def ann(lang):
    m = {}
    for kind in ("annotations", "annotationsDerived"):
        p = src / f"{kind}-{lang}.json"
        d = json.loads(p.read_text())
        m.update(d[kind]["annotations"])
    return m


en, de = ann("en"), ann("de")
TONES = range(0x1F3FB, 0x1F400)
rows = []
variants = {}  # base key (no FE0F, no tones) -> {tone: emoji}
group = ""
line_re = re.compile(r"^([0-9A-F ]+?)\s*;\s*fully-qualified\s*#\s*(\S+)\s+E(\d+\.\d+)\s+(.*)$")
for line in (src / "emoji-test.txt").read_text().splitlines():
    if line.startswith("# group:"):
        group = line.split(":", 1)[1].strip()
        continue
    m = line_re.match(line)
    if not m or group == "Component":
        continue
    cps = [int(c, 16) for c in m.group(1).split()]
    tones = {c for c in cps if c in TONES}
    if tones:
        if len(tones) == 1:
            base = tuple(c for c in cps if c not in TONES and c != 0xFE0F)
            variants.setdefault(base, {})[tones.pop()] = (m.group(2), cps)
        continue
    rows.append((m.group(2), m.group(4), group, float(m.group(3)), cps))

if font:
    from fontTools.ttLib import TTFont

    cmap = TTFont(font).getBestCmap()
    missing = {}
    for e, name, g, ver, cps in rows:
        if any(c not in cmap for c in cps if c not in (0x200D, 0xFE0F, 0x20E3)):
            missing[ver] = missing.get(ver, 0) + 1
    if missing:
        cut = min(missing)
        print(f"font lacks emoji from E{cut} on ({missing}); keeping < E{cut}", file=sys.stderr)
        rows = [r for r in rows if r[3] < cut]

    def covered(cps):
        return all(c in cmap for c in cps if c not in (0x200D, 0xFE0F, 0x20E3))
else:
    def covered(cps):
        return True


def strip(k):
    k = k.replace(" | ", " ")
    return k


lines = []
for e, name, g, ver, cps in rows:
    key = e.replace("️", "")
    base = tuple(c for c in cps if c != 0xFE0F)
    v = variants.get(base, {})
    tones = [v[t][0] for t in TONES if t in v and covered(v[t][1])]
    tones = tones if len(tones) == 5 else []
    de_words = []
    a = de.get(e) or de.get(key) or {}
    for w in a.get("tts", []) + a.get("default", []):
        for part in w.split():
            part = part.strip(",:").lower()
            if part and part not in de_words:
                de_words.append(part)
    en_words = []
    a = en.get(e) or en.get(key) or {}
    for w in a.get("tts", []) + a.get("default", []) + [name]:
        for part in w.split():
            part = part.strip(",:").lower()
            if part and part not in en_words:
                en_words.append(part)
    words = []
    for m in (en, de):
        a = m.get(e) or m.get(key) or {}
        for w in a.get("tts", []) + a.get("default", []):
            for part in w.split():
                part = part.strip(",:").lower()
                if part and part not in words:
                    words.append(part)
    for part in name.lower().split():
        part = part.strip(",:")
        if part and part not in words:
            words.append(part)
    title = (en.get(e) or en.get(key) or {}).get("tts", [name])[0]
    title_de = (de.get(e) or de.get(key) or {}).get("tts", [title])[0]
    lines.append(f"{e}\t{title}\t{g}\t{' '.join(words)}\t{title_de}\t{' '.join(tones)}\t{' '.join(de_words)}\t{' '.join(en_words)}")

out.parent.mkdir(parents=True, exist_ok=True)
out.write_text("\n".join(lines) + "\n")
print(f"{len(lines)} emoji -> {out} ({out.stat().st_size} bytes)", file=sys.stderr)
