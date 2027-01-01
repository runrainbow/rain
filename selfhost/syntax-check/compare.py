#!/usr/bin/env python3
r"""Compares the syntax port's dump with `rain dump syntax`, section by section.

    python3 selfhost/syntax-check/compare.py RAIN [--refresh] [--show N] [--only TEXT]
    python3 selfhost/syntax-check/compare.py RAIN --mutate N [--seed S]

Run from the repository root, with RAIN the Rust compiler. It dumps every .rn
file under tests/, std/ and selfhost/ with RAIN and with this drop (`rain run
--release`, which prints the port's `== file`, `== tokens`, `== ast` and
`== diagnostics` sections), and counts the files whose sections differ, showing
the first different line of a few. Naming isn't ported, so the Rust side's
naming diagnostics (E0201-E0203) are left out before comparing. Differences
that go away when Rust's `\u{..}` escapes are read as characters come from
RustDebug (debug.rn) and are counted apart. --mutate N compares N broken copies
of each file instead (cut short, a line dropped, a token inserted), to exercise
error recovery. The Rust compiler's output is cached in out/rust/ by content;
--refresh makes it again.
"""
import json, os, subprocess, sys

RAIN = sys.argv[1]
refresh = "--refresh" in sys.argv
show = 5
if "--show" in sys.argv:
    show = int(sys.argv[sys.argv.index("--show") + 1])
only = None
if "--only" in sys.argv:
    only = sys.argv[sys.argv.index("--only") + 1]
here = os.path.dirname(os.path.abspath(__file__))
out_dir = os.path.join(here, "out")
os.makedirs(os.path.join(out_dir, "rust"), exist_ok=True)

files = []
for root in ["tests", "std", "selfhost"]:
    for dirpath, dirnames, names in os.walk(root):
        if "syntax-check" in dirpath:
            continue
        for n in names:
            if n.endswith(".rn"):
                files.append(os.path.join(dirpath, n))
files.sort()
if only:
    files = [f for f in files if only in f]

# --mutate N: instead of the files themselves, N broken copies of each
# (cut short, a line dropped, a token inserted), to exercise error recovery.
if "--mutate" in sys.argv:
    import random
    count = int(sys.argv[sys.argv.index("--mutate") + 1])
    seed = 1
    if "--seed" in sys.argv:
        seed = int(sys.argv[sys.argv.index("--seed") + 1])
    rng = random.Random(seed)
    mut_dir = os.path.join(out_dir, "mut")
    os.makedirs(mut_dir, exist_ok=True)
    for old in os.listdir(mut_dir):
        os.remove(os.path.join(mut_dir, old))
    inserts = ["(", ")", "\"", "'", "#{", "}", "{", "end", "do", "def ", "if ", ",", ":", " : ", "=", "|", "[", "]", "\n", "@[", "->", "..", "?", "*", "&.", "<<-EOS\n", "%r{", "/", "\\", "0x", "1_", "case x\n", "in ", "when ", "private(", "\t", "é", "‮"]
    mutants = []
    for f in files:
        text = open(f, encoding="utf-8").read()
        for k in range(count):
            kind = rng.randrange(3)
            if kind == 0 and len(text) > 0:
                cut = rng.randrange(len(text))
                m = text[:cut]
            elif kind == 1:
                lines = text.split("\n")
                if len(lines) > 1:
                    del lines[rng.randrange(len(lines))]
                m = "\n".join(lines)
            else:
                at = rng.randrange(len(text) + 1)
                m = text[:at] + rng.choice(inserts) + text[at:]
            name = os.path.join(os.path.relpath(mut_dir), f.replace("/", "__")[:-3] + f"_{k}.rn")
            with open(name, "w", encoding="utf-8") as fh:
                fh.write(m)
            mutants.append(name)
    files = mutants
with open(os.path.join(out_dir, "list.txt"), "w") as f:
    f.write("\n".join(files) + "\n")

NAMING = {"E0201", "E0202", "E0203"}


def sections(text):
    """Splits one file's dump into its sections by `== ` headers."""
    out = {}
    cur = None
    for line in text.split("\n"):
        if line.startswith("== "):
            head = line[3:]
            key = head.split(" ")[0]
            if key == "ast":
                out["ast-head"] = head
            cur = key
            out.setdefault(cur, [])
            continue
        if cur is not None:
            out[cur].append(line)
    return out


import hashlib
rust = {}
for f in files:
    with open(f, "rb") as fh:
        digest = hashlib.sha256(fh.read()).hexdigest()[:16]
    cache = os.path.join(out_dir, "rust", f.replace("/", "__") + "." + digest)
    if refresh or not os.path.exists(cache):
        r = subprocess.run([RAIN, "dump", "syntax", f], capture_output=True)
        with open(cache, "wb") as fh:
            fh.write(r.stdout)
    with open(cache, encoding="utf-8", errors="replace") as fh:
        rust[f] = fh.read()

r = subprocess.run([RAIN, "run", "--release", here, "--", os.path.join(out_dir, "list.txt")], capture_output=True)
if r.returncode != 0:
    print(r.stderr.decode()[-3000:])
    sys.exit(1)
port_text = r.stdout.decode("utf-8", errors="replace")
port = {}
cur = None
buf = []
for line in port_text.split("\n"):
    if line.startswith("== file "):
        if cur is not None:
            port[cur] = "\n".join(buf)
        cur = line[len("== file "):]
        buf = [line]
    else:
        buf.append(line)
if cur is not None:
    port[cur] = "\n".join(buf)

import re


def unescape(line):
    """Rust's `\\u{..}` escapes turned into the characters, to tell the
    differences that come only from RustDebug.printable? (debug.rn)."""
    return re.sub(r"\\u\{([0-9a-f]+)\}", lambda m: chr(int(m.group(1), 16)), line)


debug_only = set()
counts = {"tokens": 0, "ast": 0, "diagnostics": 0}
diffs = {"tokens": [], "ast": [], "diagnostics": [], "missing": []}
identical = 0
for f in files:
    a = sections(rust[f])
    if f not in port:
        diffs["missing"].append(f)
        continue
    b = sections(port[f])
    same = True
    for key in ["tokens", "ast", "diagnostics"]:
        if key not in b:
            continue
        counts[key] += 1
        if key == "ast":
            ra = [a.get("ast-head", "")] + a.get("ast", [])
            pa = [b.get("ast-head", "")] + b.get("ast", [])
        elif key == "diagnostics":
            ra = [l for l in a.get("diagnostics", []) if l]
            pa = [l for l in b.get("diagnostics", []) if l]
            if ra and pa:
                rj = json.loads(ra[0])
                kept = [d for d in rj["diagnostics"] if d["code"] not in NAMING]
                if len(kept) != len(rj["diagnostics"]):
                    rj["diagnostics"] = kept
                    rj["summary"]["errors"] = sum(1 for d in kept if d["severity"] == "error")
                    ra = [json.dumps(rj, sort_keys=True)]
                    pa = [json.dumps(json.loads(pa[0]), sort_keys=True)]
        else:
            ra = a.get(key, [])
            pa = b.get(key, [])
        while ra and ra[-1] == "":
            ra = ra[:-1]
        while pa and pa[-1] == "":
            pa = pa[:-1]
        if ra != pa and [unescape(x) for x in ra] == [unescape(x) for x in pa]:
            debug_only.add(f)
        elif ra != pa:
            same = False
            n = 0
            while n < min(len(ra), len(pa)) and ra[n] == pa[n]:
                n += 1
            diffs[key].append((f, n, ra[n] if n < len(ra) else "<end>", pa[n] if n < len(pa) else "<end>"))
    if same and f not in debug_only:
        identical += 1

print(f"files: {len(files)}, identical in the compared sections: {identical}")
print(f"different only in how RustDebug (debug.rn) escapes a character: {len(debug_only)} {sorted(debug_only)[:6]}")
for key in ["tokens", "ast", "diagnostics"]:
    print(f"{key}: compared {counts[key]}, different {len(diffs[key])}")
    for f, n, ra, pa in diffs[key][:show]:
        print(f"  {f} line {n + 1}\n    rust: {ra[:300]}\n    port: {pa[:300]}")
if diffs["missing"]:
    print(f"missing from the port's output: {len(diffs['missing'])}", diffs["missing"][:5])
