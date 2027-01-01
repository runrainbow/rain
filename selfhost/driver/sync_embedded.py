#!/usr/bin/env python3
"""Copies what the Rust compiler embeds into the port's `embedded/` folder.

The Rust driver embeds the standard library's sources with `include_str!`
(crates/driver/src/core.rs) and the runtime (`RUNTIME_C`,
crates/codegen_llvm/src/lib.rs). The port embeds them with Rain's own
`embed`, whose patterns must stay inside the drop's folder (PORTING.md gap
48), so it keeps a byte copy of exactly those files here:
`embedded/std/<path under std/>` and `embedded/runtime/rain_rt.c`, and
the error codes' explanations (`rain explain`) in
`embedded/crates/diagnostics/explain/`. Run this
after changing any of them; `rain test` in selfhost/driver fails while a
copy is out of date.

    python3 selfhost/driver/sync_embedded.py
"""

import os
import re
import shutil
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.normpath(os.path.join(HERE, "..", ".."))
OUT = os.path.join(HERE, "embedded")


def wanted():
    """Repository paths of the embedded files, in core.rs's order."""
    out = []
    with open(os.path.join(ROOT, "crates/driver/src/core.rs"), encoding="utf-8") as f:
        core = f.read()
    for m in re.finditer(r'include_str!\("\.\./\.\./\.\./([^"]+)"\)', core):
        out.append(m.group(1))
    with open(os.path.join(ROOT, "crates/codegen_llvm/src/lib.rs"), encoding="utf-8") as f:
        lib = f.read()
    m = re.search(r'RUNTIME_C: &str = include_str!\("\.\./\.\./\.\./([^"]+)"\)', lib)
    if not m:
        sys.exit("sync_embedded: no RUNTIME_C in crates/codegen_llvm/src/lib.rs")
    out.append(m.group(1))
    # `rain explain`'s texts (crates/diagnostics/src/codes.rs includes
    # explain/CODE.md for each code).
    explain = "crates/diagnostics/explain"
    for name in sorted(os.listdir(os.path.join(ROOT, explain))):
        if name.endswith(".md"):
            out.append(f"{explain}/{name}")
    return out


def read(path):
    with open(path, "rb") as f:
        return f.read()


def main():
    files = wanted()
    keep = set()
    changed = 0
    for rel in files:
        src = os.path.join(ROOT, rel)
        dst = os.path.join(OUT, rel)
        keep.add(os.path.normpath(dst))
        os.makedirs(os.path.dirname(dst), exist_ok=True)
        if not os.path.exists(dst) or read(src) != read(dst):
            shutil.copyfile(src, dst)
            changed += 1
    # crates/driver/build.rs writes version.txt (`rain --version`'s
    # commit and date; not committed).
    keep.add(os.path.normpath(os.path.join(OUT, "version.txt")))
    removed = 0
    for base, _dirs, names in os.walk(OUT, topdown=False):
        for n in names:
            p = os.path.normpath(os.path.join(base, n))
            if p not in keep:
                os.remove(p)
                removed += 1
        if not os.listdir(base) and base != OUT:
            os.rmdir(base)
    print(f"sync_embedded: {len(files)} files, {changed} copied, {removed} removed")


main()
