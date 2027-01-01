#!/usr/bin/env python3
"""Fills install.sh in for a release:

    python3 -I tools/release/installer.py VERSION FOLDER > install.sh

FOLDER has the release's `.sha256` files. A system without one is left out,
and the script says there's no download for it."""
import os, re, sys

version, folder = sys.argv[1:]
text = open(os.path.join(os.path.dirname(os.path.abspath(__file__)), "install.sh"), encoding="utf8").read()
if not re.fullmatch(r"\d+\.\d+\.\d+(?:-[0-9A-Za-z.]+)?", version):
    sys.exit(f"not a version: {version}")
found = 0
for system in ["macos-arm64", "linux-arm64", "linux-x86_64"]:
    path = os.path.join(folder, f"rain-{version}-{system}.tar.gz.sha256")
    if not os.path.exists(path):
        print(f"no download for {system}", file=sys.stderr)
        continue
    sum = open(path).read().split()[0]
    if not re.fullmatch(r"[0-9a-f]{64}", sum):
        sys.exit(f"{path}: not a SHA-256")
    text = text.replace(f"@SUM_{system.upper().replace('-', '_')}@", sum)
    found += 1
if not found:
    sys.exit(f"no .sha256 files for {version} in {folder}")
sys.stdout.write(text.replace("@VERSION@", version))
