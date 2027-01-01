#!/usr/bin/env python3
"""Dev mode benchmarks: runs each bench/NAME.rn with `rain run` (a native
dev build, the flavor `rain dev` runs), its loop counts divided by 100
(see DIVIDE; the sizes the interpreter could run, so results compare with
its saved ones), plus the programs in bench/dev/, and prints
the median CPU time of each. Each case runs once untimed first, which builds it; the timed runs reuse the
binary, so they measure `rain run`'s own start-up plus the program.

    bench/dev.py [--rain BIN] [--baseline BIN] [--runs N] [--filter TEXT]
                 [--save LABEL] [--compare FILE]

--baseline runs another `rain` the same way, alternating with --rain so
both see the same load, checks the outputs match, and prints the speedup.
--save writes bench/results/dev-DATE-LABEL.json; --compare FILE prints each
time next to that file's (against an interpreter run, the speedup). The
interpreter was removed on 2026-11-01 (tag `interpreter-final`); --fast,
which ran `rain run --fast` while plain `rain run` interpreted, is what
`rain run` does now, and is accepted and ignored.
"""
import argparse, datetime, json, os, platform, re, resource, statistics, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(HERE, "out", "dev")


# How much smaller each benchmark's loop counts are in dev mode (100 unless
# listed), so each runs in about a second or two.
DIVIDE = {"vec2": 500, "hash": 10, "strings": 3, "loops": 50, "procs": 30}


def scaled(name, src):
    """Loop counts of 100,000 or more, divided (and `fib(40)` made `fib(31)`)."""
    d = DIVIDE.get(name, 100)
    def f(m):
        v = int(m.group(0).replace("_", ""))
        return f"{v // d:_}" if v >= 100_000 else m.group(0)
    return re.sub(r"\b\d{1,3}(?:_\d{3})+\b", f, src).replace("fib(40)", "fib(31)")


def cases(flt):
    os.makedirs(OUT, exist_ok=True)
    out = []
    for f in sorted(os.listdir(HERE)):
        if f.endswith(".rn") and flt in f:
            dst = os.path.join(OUT, f)
            with open(os.path.join(HERE, f)) as s, open(dst, "w") as d:
                d.write(scaled(f[:-3], s.read()))
            out.append((f[:-3], ["run", dst], ROOT))
    dev = os.path.join(HERE, "dev")
    for f in sorted(os.listdir(dev)):
        if f.endswith(".rn") and flt in f:
            out.append(("dev/" + f[:-3], ["run", os.path.join(dev, f)], ROOT))
    return out


def cpu_time(cmd, cwd):
    """CPU seconds (user and system) of one run, and its output."""
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    p = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if p.returncode != 0:
        sys.exit(f"{' '.join(cmd)} failed:\n{p.stdout}{p.stderr}")
    t = (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime)
    # Test runs print timings; compare what passed, not how long it took.
    text = re.sub(r"\d+(\.\d+)?\s*(ms|s)\b", "", p.stdout)
    return t, text


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default=os.path.join(ROOT, "target", "release", "rain"))
    ap.add_argument("--baseline")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--filter", default="")
    ap.add_argument("--save", metavar="LABEL")
    ap.add_argument("--compare", metavar="FILE")
    ap.add_argument("--fast", action="store_true", help=argparse.SUPPRESS)
    ap.add_argument("--panic", choices=["unwind", "abort"], help="pass --panic to `rain run` and `rain test`")
    args = ap.parse_args()
    old = {}
    if args.compare:
        with open(args.compare) as f:
            old = {r["name"]: r["time"] for r in json.load(f)["results"]}
    rows = []
    for name, cmd, cwd in cases(args.filter):
        if args.panic:
            cmd = cmd[:1] + ["--panic=" + args.panic] + cmd[1:]
        times, base, outs = [], [], set()
        # Build it first: the timed runs reuse the binary.
        cpu_time([args.rain] + cmd, cwd)
        if args.baseline:
            cpu_time([args.baseline] + cmd, cwd)
        for _ in range(args.runs):
            t, o = cpu_time([args.rain] + cmd, cwd)
            times.append(t)
            outs.add(o)
            if args.baseline:
                t, o = cpu_time([args.baseline] + cmd, cwd)
                base.append(t)
                outs.add(o)
        if len(outs) > 1:
            sys.exit(f"{name}: the outputs differ")
        row = {"name": name, "time": statistics.median(times)}
        line = f"{name:24} {row['time']:8.3f}s"
        if base:
            row["baseline"] = statistics.median(base)
            line += f"   baseline {row['baseline']:8.3f}s   {row['baseline'] / row['time']:5.2f}x"
        if name in old:
            line += f"   was {old[name]:8.3f}s   {old[name] / row['time']:5.2f}x"
        print(line, flush=True)
        rows.append(row)
    if args.save:
        commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT,
                                capture_output=True, text=True).stdout.strip()
        path = os.path.join(HERE, "results",
                            f"dev-{datetime.date.today().isoformat()}-{args.save}.json")
        with open(path, "w") as f:
            json.dump({"date": datetime.date.today().isoformat(), "commit": commit,
                       "machine": platform.machine(), "system": platform.platform(),
                       "label": args.save, "results": rows}, f, indent=2)
            f.write("\n")
        print(f"saved {os.path.relpath(path, ROOT)}")


if __name__ == "__main__":
    main()
