#!/usr/bin/env python3
"""The licenses of what a ready-made `rain` holds, for its download:

    python3 -I tools/release/notices.py LLVM_LICENSE ZSTD_LICENSE [LIBFFI_LICENSE] > THIRD-PARTY.txt

The Rust crates linked into it (from `cargo tree`), LLVM, zstd and,
on Linux, libffi. Stops when one has no license text to give."""
import os, re, subprocess, sys

HERE = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
WORDS = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")
RULE = "-" * 76


def texts(folder):
    names = sorted(n for n in os.listdir(folder) if n.upper().startswith(WORDS) and os.path.isfile(os.path.join(folder, n)))
    # Under "MIT or Apache-2.0", MIT's text is the shorter one to carry.
    mit = [n for n in names if "MIT" in n.upper()]
    return [open(os.path.join(folder, n), encoding="utf8").read().strip() for n in (mit[:1] or names)]


def main():
    llvm, zstd, *ffi = sys.argv[1:]
    tree = subprocess.run(["cargo", "tree", "--locked", "-p", "rain_driver", "-e", "normal", "--prefix", "none",
                           "--no-default-features", "--features", "bundled-llvm", "-f", "{p}|{l}"],
                          cwd=HERE, check=True, capture_output=True, text=True).stdout
    crates = sorted({(m[1], m[2], m[3]) for m in re.finditer(r"^(\S+) v(\S+)(?: \(proc-macro\))?\|([^(\n]*?) *(?:\(\*\))?$", tree, re.M)})
    registry = os.path.join(os.environ.get("CARGO_HOME", os.path.expanduser("~/.cargo")), "registry", "src")
    groups, missing, bare = {}, [], []
    for name, version, license in crates:
        found = [os.path.join(registry, r, f"{name}-{version}") for r in os.listdir(registry)]
        found = [f for f in found if os.path.isdir(f)]
        text = texts(found[0]) if found else []
        if not text and "Apache-2.0" in license:
            # Some leave the text out of their package: Apache's is the same
            # for all.
            bare.append(f"{name} {version}")
            continue
        if not text:
            missing.append(f"{name} {version} ({license.strip()})")
            continue
        groups.setdefault("\n\n".join(text), []).append(f"{name} {version}")
        if name == "inkwell":
            apache = "\n\n".join(text)
    groups[apache] += bare
    if missing:
        sys.exit("no license text for: " + ", ".join(missing))
    groups.setdefault(open(llvm, encoding="utf8").read().strip(), []).append("LLVM 22 (https://llvm.org)")
    groups.setdefault(open(zstd, encoding="utf8").read().strip(), []).append("zstd (https://facebook.github.io/zstd)")
    for path in ffi:
        groups.setdefault(open(path, encoding="utf8").read().strip(), []).append("libffi (https://sourceware.org/libffi)")
    # Rust's own library is in every Rust program.
    rust = subprocess.run(["rustc", "--print", "sysroot"], cwd=HERE, check=True, capture_output=True, text=True).stdout.strip()
    rust = [os.path.join(rust, "share", "doc", f) for f in ("rust/LICENSE-MIT", "rustc/LICENSE-MIT", "rust/licenses/MIT.txt")]
    rust = [f for f in rust if os.path.exists(f)]
    if not rust:
        sys.exit("no license text for Rust's standard library")
    groups.setdefault(open(rust[0], encoding="utf8").read().strip(), []).append("Rust's standard library, copyright The Rust Project Developers (https://rust-lang.org)")
    print("This `rain` holds code by others, under the licenses below. Programs you\nbuild with it don't hold LLVM or these crates.")
    for text, names in sorted(groups.items(), key=lambda g: g[1][0].lower()):
        print(f"\n\n{RULE}\n{', '.join(names)}\n{RULE}\n\n{text}")


main()
