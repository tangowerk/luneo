#!/usr/bin/env bash
# Packs and signs luneo's browser extension: assets/browser-ext/{manifest.json,sw.js} →
# assets/browser-ext/dist/{luneo.crx,update.xml,source.hash}, the policy → contrib/browser/luneo.json.
# Run it after every change to the extension, with a higher "version" in its manifest (Chrome ignores
# the same or a lower one). The project's private key stays out of the repo: $LUNEO_EXT_KEY, default
# ~/.config/luneo-signing/browser-ext.pem. Without that key nobody can publish an update under the
# same id: keep a backup. Needs Google Chrome or Chromium (it packs), openssl and python.
set -euo pipefail
cd "$(dirname "$0")/.."
key=${LUNEO_EXT_KEY:-$HOME/.config/luneo-signing/browser-ext.pem}
[ -r "$key" ] || { echo "no signing key at $key" >&2; exit 1; }
src=assets/browser-ext out=assets/browser-ext/dist
browser=$(command -v google-chrome-stable || command -v chromium) || { echo "needs Google Chrome or Chromium" >&2; exit 1; }
work=$(mktemp -d); trap 'rm -rf "$work"' EXIT
# The worker is named after its content: Chrome caches it by name.
python3 -I - "$src" "$work" "$out" "$key" <<'P'
import base64, hashlib, json, os, re, subprocess, sys
src, work, out, key = sys.argv[1:]
man, sw = (open(f"{src}/{f}", "rb").read() for f in ("manifest.json", "sw.js"))
h = 0xCBF29CE484222325
for b in man + sw:
    h = (h ^ b) * 0x100000001B3 % 2**64
m = json.loads(man)
der = subprocess.run(["openssl", "pkey", "-in", key, "-pubout", "-outform", "DER"], capture_output=True, check=True).stdout
if base64.b64encode(der).decode() != m["key"]:
    sys.exit("the key doesn't belong to the manifest's \"key\"")
ext = "".join(chr(97 + int(c, 16)) for c in hashlib.sha256(der).hexdigest()[:32])
num = lambda v: [int(x) for x in v.split(".")]
try:
    old_hash, old_ver = open(f"{out}/source.hash").read().split()
    if old_hash != f"{h:016x}" and num(m["version"]) <= num(old_ver):
        sys.exit(f"the extension changed: raise its version above {old_ver}")
except FileNotFoundError:
    pass
m["background"]["service_worker"] = f"sw-{h:016x}.js"
del m["key"]
os.makedirs(f"{work}/ext"); os.makedirs(out, exist_ok=True)
json.dump(m, open(f"{work}/ext/manifest.json", "w"), indent=2)
open(f"{work}/ext/sw-{h:016x}.js", "wb").write(sw)
open(f"{out}/source.hash", "w").write(f"{h:016x} {m['version']}\n")
open(f"{out}/update.xml", "w").write(f"""<?xml version='1.0' encoding='UTF-8'?>
<gupdate xmlns='http://www.google.com/update2/response' protocol='2.0'>
  <app appid='{ext}'>
    <updatecheck codebase='file:///usr/share/luneo/browser/luneo.crx' version='{m['version']}'/>
  </app>
</gupdate>
""")
policy = {"ExtensionSettings": {ext: {"installation_mode": "force_installed", "update_url": "file:///usr/share/luneo/browser/update.xml", "override_update_url": True}}}
open("contrib/browser/luneo.json", "w").write(json.dumps(policy, indent=2) + "\n")
print(f"{ext} {m['version']}")
P
"$browser" --headless=new --user-data-dir="$work/profile" --no-first-run --pack-extension="$work/ext" --pack-extension-key="$key" >/dev/null 2>&1 || true
[ -s "$work/ext.crx" ] || { echo "the browser packed nothing" >&2; exit 1; }
install -m644 "$work/ext.crx" "$out/luneo.crx"
ls -l "$out"
