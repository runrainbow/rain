#!/usr/bin/env python3
"""Rain vs Rust benchmarks: builds each NAME.rn with `rain build` and each
NAME.rs with rustc -O3 (plus a build with overflow checks, since Rain always
checks), checks the outputs match, and prints median wall times.

    bench/run.py [--runs N] [--filter TEXT] [--json] [--save [LABEL]] [--panic abort]

--save writes bench/results/DATE[-LABEL].json (times, machine, commit), to
compare later runs against; --compare FILE prints each time next to it.
"""
import argparse, datetime, json, os, platform, statistics, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(HERE, "out")
RAIN = os.path.join(ROOT, "target", "debug", "rain")
# `--panic abort`: build Rain's side with `panic: abort` (SPEC §7).
PANIC = []


def build(name):
    os.makedirs(OUT, exist_ok=True)
    rn, rs = os.path.join(HERE, name + ".rn"), os.path.join(HERE, name + ".rs")
    bins = {
        "rain": os.path.join(OUT, name + "-rain"),
        "rust": os.path.join(OUT, name + "-rust"),
        "rust-checked": os.path.join(OUT, name + "-rust-checked"),
    }
    subprocess.run([RAIN, "build", *PANIC, rn, "-o", bins["rain"]], check=True, capture_output=True)
    subprocess.run(["rustc", "-C", "opt-level=3", rs, "-o", bins["rust"]], check=True)
    subprocess.run(["rustc", "-C", "opt-level=3", "-C", "overflow-checks=on", rs,
                    "-o", bins["rust-checked"]], check=True)
    return bins


def time_it(path, runs):
    times, out = [], None
    for _ in range(runs):
        start = time.perf_counter()
        p = subprocess.run([path], capture_output=True, text=True, check=True)
        times.append(time.perf_counter() - start)
        out = p.stdout
    return statistics.median(times), out


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--filter", default="")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--save", nargs="?", const="", default=None, metavar="LABEL")
    ap.add_argument("--compare", metavar="FILE")
    ap.add_argument("--panic", choices=["unwind", "abort"])
    args = ap.parse_args()
    if args.panic:
        PANIC.append("--panic=" + args.panic)
    names = sorted(f[:-3] for f in os.listdir(HERE) if f.endswith(".rn") and args.filter in f)
    rows = []
    for name in names:
        bins = build(name)
        result = {"name": name}
        outputs = {}
        for kind, path in bins.items():
            t, out = time_it(path, args.runs)
            result[kind] = t
            result[kind + "-size"] = os.path.getsize(path)
            outputs[kind] = out
        if len(set(outputs.values())) != 1:
            print(f"{name}: outputs differ: {outputs}", file=sys.stderr)
            sys.exit(1)
        rows.append(result)
    if args.save is not None:
        save(rows, args)
    if args.json:
        print(json.dumps(rows, indent=2))
        return
    old = {}
    if args.compare:
        with open(args.compare) as f:
            old = {r["name"]: r for r in json.load(f)["results"]}
    head = (f"{'benchmark':<10} {'rain':>8} {'rust':>8} {'ratio':>7} {'rust+ovf':>9} {'ratio':>7}"
            f" {'rain KB':>8} {'rust KB':>8}")
    print(head + (f" {'rain then':>10} {'change':>7}" if old else ""))
    for r in rows:
        line = (f"{r['name']:<10} {r['rain']:>7.3f}s {r['rust']:>7.3f}s {r['rain']/r['rust']:>6.2f}x "
                f"{r['rust-checked']:>8.3f}s {r['rain']/r['rust-checked']:>6.2f}x"
                f" {r['rain-size']/1024:>8.0f} {r['rust-size']/1024:>8.0f}")
        if r["name"] in old:
            then = old[r["name"]]["rain"]
            line += f" {then:>9.3f}s {r['rain']/then:>6.2f}x"
        print(line)


def machine():
    try:
        cpu = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"],
                             capture_output=True, text=True).stdout.strip()
    except OSError:
        cpu = ""
    return cpu or platform.processor() or platform.machine()


def save(rows, args):
    commit = subprocess.run(["git", "-C", ROOT, "rev-parse", "--short", "HEAD"],
                            capture_output=True, text=True).stdout.strip()
    rustc = subprocess.run(["rustc", "--version"], capture_output=True, text=True).stdout.strip()
    day = datetime.date.today().isoformat()
    name = day + (f"-{args.save}" if args.save else "") + ".json"
    os.makedirs(os.path.join(HERE, "results"), exist_ok=True)
    path = os.path.join(HERE, "results", name)
    data = {
        "date": day,
        "commit": commit,
        "machine": machine(),
        "os": f"{platform.system()} {platform.release()}",
        "rustc": rustc,
        "runs": args.runs,
        "unit": "seconds, median wall time",
        "results": rows,
    }
    with open(path, "w") as f:
        json.dump(data, f, indent=2)
        f.write("\n")
    print(f"saved {os.path.relpath(path, ROOT)}", file=sys.stderr)


if __name__ == "__main__":
    main()
