#!/usr/bin/env python3
"""Dev-flavor native code (`rain build --fast`, what `rain dev` runs) against
release builds, at the benchmarks' full size: builds each bench/NAME.rn
both ways, checks the outputs match, and prints the median CPU time of
each binary (build time left out).

    bench/fast.py [--rain BIN] [--runs N] [--filter TEXT] [--interp FILE]

--interp FILE (a `dev.py --save` result of the interpreter) adds an
estimate of the interpreter at full size: its time there times the loop
count divisor (`fib(31)` is about 76 times less work than `fib(40)`).
"""
import argparse, json, os, resource, statistics, subprocess, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
OUT = os.path.join(HERE, "out", "fast")
sys.path.insert(0, HERE)
from dev import DIVIDE  # noqa: E402


def cpu_time(cmd):
    before = resource.getrusage(resource.RUSAGE_CHILDREN)
    p = subprocess.run(cmd, capture_output=True, text=True)
    after = resource.getrusage(resource.RUSAGE_CHILDREN)
    if p.returncode != 0:
        sys.exit(f"{' '.join(cmd)} failed:\n{p.stdout}{p.stderr}")
    return (after.ru_utime - before.ru_utime) + (after.ru_stime - before.ru_stime), p.stdout


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default=os.path.join(ROOT, "target", "release", "rain"))
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--filter", default="")
    ap.add_argument("--interp", metavar="FILE")
    args = ap.parse_args()
    interp = {}
    if args.interp:
        with open(args.interp) as f:
            interp = {r["name"]: r["time"] for r in json.load(f)["results"]}
    os.makedirs(OUT, exist_ok=True)
    head = f"{'':10} {'release':>9} {'fast':>9} {'fast/rel':>9}"
    if interp:
        head += f" {'interp (est.)':>14} {'interp/fast':>12}"
    print(head)
    for f in sorted(os.listdir(HERE)):
        if not f.endswith(".rn") or args.filter not in f:
            continue
        name = f[:-3]
        times, outs = {}, set()
        for mode in ["release", "fast"]:
            exe = os.path.join(OUT, f"{name}-{mode}")
            build = [args.rain, "build", os.path.join(HERE, f), "-o", exe]
            if mode == "fast":
                build.insert(2, "--fast")
            subprocess.run(build, check=True, capture_output=True)
            ts = []
            for _ in range(args.runs):
                t, o = cpu_time([exe])
                ts.append(t)
                outs.add(o)
            times[mode] = statistics.median(ts)
        if len(outs) > 1:
            sys.exit(f"{name}: the outputs differ")
        r, fa = times["release"], times["fast"]
        line = f"{name:10} {r:8.3f}s {fa:8.3f}s {fa / r:8.1f}x"
        if name in interp:
            est = interp[name] * (76 if name == "fib" else DIVIDE.get(name, 100))
            line += f" {est:13.1f}s {est / fa:11.0f}x"
        print(line, flush=True)


if __name__ == "__main__":
    main()
