#!/usr/bin/env python3
"""Compile times: Rain against Rust (or Go), on the same programs.

    bench/compile.py [--vs rust|go] [--runs N] [--lines N[,N...]] [--json] [--save [LABEL]]

Programs: a generated one of each size in --lines (the same functions in
both languages: loops, arrays, strings), and the eight run-time benchmarks
(bench/NAME.rn and NAME.rs, tiny). Each case is timed --runs times; the
table shows medians.

  check   rain check                  rustc --emit=metadata (types only)
  dev     rain run (a dev build of    rustc (debug) and run it
          the program as it is after
          the last run's edits)
  build   rain build, every unit of   rustc -C opt-level=3
          the program compiled again
          (the standard library's
          units cached, as Rust's
          std is precompiled)
  edit    rain build after changing   (rustc has no incremental
          one function                 mode for a single file)
  first   rain build with an empty    rustc -C opt-level=3
          cache (runtime and std too)
  setup   rain build of a new program  rustc -C opt-level=3
          after `rain setup` (std and
          runtime precompiled once,
          as Rust ships its std)

With --vs go, the same generated programs in Go (go 1.20 or later), each
case with GOCACHE in the run's own directory and GOTOOLCHAIN=local:

  check   go vet (types, plus vet's analyzers: Go has no types-only check)
  dev     go run
  build   go build (Go always optimizes; its std is in the warm cache)
  edit    go build after changing the last function (Go recompiles the
          whole package)
  first   go build with an empty GOCACHE (Go compiles its runtime and
          std into the cache on first use)
  setup   go build with the std already cached (as after `rain setup`)

--small (the eight run-time benchmarks) has Rust twins only.

Uses target/release/rain (built first if missing). --save writes
bench/results/compile-DATE[-LABEL].json (compile-go-... with --vs go).
"""
import argparse, datetime, json, os, platform, shutil, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
RAIN = os.path.join(ROOT, "target", "release", "rain")
# `--panic abort`: Rain builds with `panic: abort` (SPEC §7).
PANIC = []
CASES = ["check", "dev", "build", "edit", "first", "setup"]
SMALL = ["arrays", "dyn", "fib", "hash", "loops", "procs", "strings", "vec2"]


def generate(lines, dir):
    """A program of about `lines` lines in each language, printing one sum."""
    n = max(1, lines // 18)
    rn, rs, go = [], [], []
    for i in range(n):
        go.append(f"""func f{i}(n int64) int64 {{
\tvar total int64 = 0
\tvar i int64 = 0
\titems := []int64{{}}
\tfor i < n {{
\t\tif i%3 == {i % 3} {{
\t\t\ttotal += i * {i % 7 + 1}
\t\t}} else {{
\t\t\ttotal -= 1
\t\t}}
\t\titems = append(items, total)
\t\ti++
\t}}
\ts := fmt.Sprintf("v%d", total)
\treturn total + int64(len(s)) + int64(len(items))
}}
""")
        rn.append(f"""def f{i}(n : Int64) : Int64
  total = 0_i64
  i = 0_i64
  items = [] of Int64
  while i < n
    if i % 3 == {i % 3}
      total += i * {i % 7 + 1}
    else
      total -= 1
    end
    items << total
    i += 1
  end
  s = "v#{{total}}"
  total + s.size + items.size
end
""")
        rs.append(f"""fn f{i}(n: i64) -> i64 {{
    let mut total: i64 = 0;
    let mut i: i64 = 0;
    let mut items: Vec<i64> = Vec::new();
    while i < n {{
        if i % 3 == {i % 3} {{
            total += i * {i % 7 + 1};
        }} else {{
            total -= 1;
        }}
        items.push(total);
        i += 1;
    }}
    let s = format!("v{{}}", total);
    total + s.len() as i64 + items.len() as i64
}}
""")
    rn.append("sum = 0_i64\n" + "".join(f"sum += f{i}(10)\n" for i in range(n)) + "puts sum\n")
    rs.append("fn main() {\n    let mut sum: i64 = 0;\n"
              + "".join(f"    sum += f{i}(10);\n" for i in range(n))
              + "    println!(\"{}\", sum);\n}\n")
    go.insert(0, "package main\n\nimport \"fmt\"\n")
    go.append("func main() {\n\tvar sum int64 = 0\n"
              + "".join(f"\tsum += f{i}(10)\n" for i in range(n))
              + "\tfmt.Println(sum)\n}\n")
    name = f"gen{lines}"
    with open(os.path.join(dir, name + ".go"), "w") as f:
        f.write("\n".join(go))
    with open(os.path.join(dir, name + ".rn"), "w") as f:
        f.write("\n".join(rn))
    with open(os.path.join(dir, name + ".rs"), "w") as f:
        f.write("\n".join(rs))
    return name


def timed(cmd, env=None, cwd=None):
    start = time.perf_counter()
    subprocess.run(cmd, check=True, capture_output=True, env=env, cwd=cwd)
    return time.perf_counter() - start


def rain_env(cache):
    env = dict(os.environ)
    env["RAIN_CACHE_DIR"] = cache
    return env


def go_env(cache):
    env = dict(os.environ)
    env["GOCACHE"] = cache
    env["GOTOOLCHAIN"] = "local"
    env["GO111MODULE"] = "off"
    return env


def measure_go(name, src, work, runs):
    """Median times for each case, Rain and Go."""
    rn = os.path.join(src, name + ".rn")
    w = os.path.join(work, name + "-go")
    os.makedirs(w, exist_ok=True)
    out = {"name": name, "lines": sum(1 for _ in open(rn))}
    cases = {k: ([], []) for k in CASES}
    warm, gwarm = os.path.join(w, "cache"), os.path.join(w, "gocache")
    copy, gcopy = os.path.join(w, "prog.rn"), os.path.join(w, "prog.go")
    shutil.copy(rn, copy)
    shutil.copy(os.path.join(src, name + ".go"), gcopy)
    text, gtext = open(rn).read(), open(gcopy).read()
    subprocess.run([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                   check=True, capture_output=True, env=rain_env(warm))
    subprocess.run(["go", "build", "-o", os.path.join(w, "gprog"), gcopy],
                   check=True, capture_output=True, env=go_env(gwarm), cwd=w)
    gbuild = ["go", "build", "-o", os.path.join(w, "gprog"), gcopy]
    for r in range(runs):
        cases["check"][0].append(timed([RAIN, "check", copy], rain_env(warm)))
        cases["check"][1].append(timed(["go", "vet", gcopy], go_env(gwarm), cwd=w))
        cases["dev"][0].append(timed([RAIN, "run", *PANIC, copy], rain_env(warm)))
        cases["dev"][1].append(timed(["go", "run", gcopy], go_env(gwarm), cwd=w))
        # build: every function moves, by a different number of lines each
        # run (see measure), so the whole program compiles again.
        with open(copy, "w") as f:
            f.write(f"# run {r}\n" * (r + 2) + text)
        with open(gcopy, "w") as f:
            f.write(f"// run {r}\n" + gtext)
        cases["build"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(warm)))
        go_build = timed(gbuild, go_env(gwarm), cwd=w)
        cases["build"][1].append(go_build)
        # edit: a change at the end.
        with open(copy, "a") as f:
            f.write(f"puts {r}\n")
        with open(gcopy, "a") as f:
            f.write(f"\nfunc extra{r}() int {{ return {r} }}\n")
        cases["edit"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                      rain_env(warm)))
        cases["edit"][1].append(timed(gbuild, go_env(gwarm), cwd=w))
        # first: empty caches on both sides.
        cold, gcold = tempfile.mkdtemp(dir=w), tempfile.mkdtemp(dir=w)
        cases["first"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(cold)))
        cases["first"][1].append(timed(gbuild, go_env(gcold), cwd=w))
        shutil.rmtree(cold)
        shutil.rmtree(gcold)
        # setup: Rain after `rain setup`; Go with its std already cached.
        fresh = tempfile.mkdtemp(dir=w)
        subprocess.run([RAIN, "setup"], check=True, capture_output=True, env=rain_env(fresh))
        cases["setup"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(fresh)))
        cases["setup"][1].append(go_build)
        shutil.rmtree(fresh)
    # Both print the same sum.
    a = subprocess.run([os.path.join(w, "prog")], capture_output=True, text=True).stdout.split()[0]
    b = subprocess.run([os.path.join(w, "gprog")], capture_output=True, text=True).stdout.split()[0]
    if a != b:
        sys.exit(f"{name}: Rain printed {a}, Go {b}")
    for k, (x, y) in cases.items():
        out[k] = {"rain": statistics.median(x), "go": statistics.median(y)}
    return out


def measure(name, src, work, runs, dev=True):
    """Median times for each case, Rain and Rust. `dev` is left out for the
    run-time benchmarks, whose programs take seconds to run."""
    rn, rs = os.path.join(src, name + ".rn"), os.path.join(src, name + ".rs")
    w = os.path.join(work, name)
    os.makedirs(w, exist_ok=True)
    out = {"name": name, "lines": sum(1 for _ in open(rn))}
    cases = {k: ([], []) for k in CASES}
    warm = os.path.join(w, "cache")
    copy = os.path.join(w, "prog.rn")
    shutil.copy(rn, copy)
    subprocess.run([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                   check=True, capture_output=True, env=rain_env(warm))
    text = open(rn).read()
    for r in range(runs):
        # check and dev
        cases["check"][0].append(timed([RAIN, "check", copy], rain_env(warm)))
        cases["check"][1].append(timed(["rustc", "--emit=metadata", rs, "-o",
                                        os.path.join(w, "m.rmeta")], cwd=w))
        if dev:
            cases["dev"][0].append(timed([RAIN, "run", *PANIC, copy], rain_env(warm)))
            t = timed(["rustc", rs, "-o", os.path.join(w, "dbg")], cwd=w)
            cases["dev"][1].append(t + timed([os.path.join(w, "dbg")]))
        # build: new first lines move every function, so each of the
        # program's units compiles again; std's stay cached. Each run moves
        # them by a different number of lines: objects record positions,
        # so equal shifts would find the previous run's objects cached.
        with open(copy, "w") as f:
            f.write(f"# run {r}\n" * (r + 2) + text)
        cases["build"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(warm)))
        rust_o = timed(["rustc", "-C", "opt-level=3", rs, "-o", os.path.join(w, "rel")], cwd=w)
        cases["build"][1].append(rust_o)
        # edit: one more line at the end changes only the last unit.
        with open(copy, "a") as f:
            f.write(f"puts {r}\n")
        cases["edit"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                      rain_env(warm)))
        cases["edit"][1].append(rust_o)
        # first: an empty cache.
        cold = tempfile.mkdtemp(dir=w)
        cases["first"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(cold)))
        cases["first"][1].append(rust_o)
        shutil.rmtree(cold)
        # setup: `rain setup` (not timed), then a first build.
        fresh = tempfile.mkdtemp(dir=w)
        subprocess.run([RAIN, "setup"], check=True, capture_output=True, env=rain_env(fresh))
        cases["setup"][0].append(timed([RAIN, "build", *PANIC, copy, "-o", os.path.join(w, "prog")],
                                       rain_env(fresh)))
        cases["setup"][1].append(rust_o)
        shutil.rmtree(fresh)
    for k, (a, b) in cases.items():
        if a:
            out[k] = {"rain": statistics.median(a), "rust": statistics.median(b)}
    return out


def row(r, vs="rust"):
    cells = []
    for k in CASES:
        if k not in r:
            cells.append("-")
            continue
        a, b = r[k]["rain"], r[k][vs]
        cells.append(f"{a:5.2f}/{b:5.2f} {b / a:5.1f}x")
    return f"{r['name']:<10} {r['lines']:>6}  " + "  ".join(f"{c:>18}" for c in cells)


def machine():
    return {"system": platform.system(), "machine": platform.machine(),
            "cpus": os.cpu_count(), "python": platform.python_version()}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--vs", choices=["rust", "go"], default="rust")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--lines", default="1000,5000,20000")
    ap.add_argument("--small", action="store_true", help="also the eight run-time benchmarks")
    ap.add_argument("--json", action="store_true")
    ap.add_argument("--save", nargs="?", const="", default=None, metavar="LABEL")
    ap.add_argument("--panic", choices=["unwind", "abort"])
    args = ap.parse_args()
    if args.panic:
        PANIC.append("--panic=" + args.panic)
    if not os.path.exists(RAIN):
        subprocess.run(["cargo", "build", "--release", "-q"], cwd=ROOT, check=True)
    work = tempfile.mkdtemp(prefix="rain-compile-bench-")
    gen = os.path.join(work, "src")
    os.makedirs(gen)
    rows = []
    if not args.json:
        print(f"{'program':<10} {'lines':>6}  " + "  ".join(f"{k:>18}" for k in CASES))
        print(f"{'':<10} {'':>6}  " + "  ".join(f"{'rain/' + args.vs + ' s':>18}" for _ in CASES), flush=True)
    todo = [(generate(int(x), gen), gen, True) for x in args.lines.split(",") if x]
    if args.small and args.vs == "rust":
        todo += [(name, HERE, False) for name in SMALL]
    for name, src, dev in todo:
        if args.vs == "go":
            rows.append(measure_go(name, src, work, args.runs))
        else:
            rows.append(measure(name, src, work, args.runs, dev))
        if not args.json:
            print(row(rows[-1], args.vs), flush=True)
    shutil.rmtree(work)
    if args.save is not None:
        day = datetime.date.today().isoformat()
        prefix = "compile" if args.vs == "rust" else f"compile-{args.vs}"
        name = f"{prefix}-{day}" + (f"-{args.save}" if args.save else "") + ".json"
        commit = subprocess.run(["git", "rev-parse", "--short", "HEAD"], cwd=ROOT,
                                capture_output=True, text=True).stdout.strip()
        path = os.path.join(HERE, "results", name)
        with open(path, "w") as f:
            json.dump({"date": day, "commit": commit, "machine": machine(), "results": rows}, f, indent=2)
        print(f"saved {os.path.relpath(path, ROOT)}", file=sys.stderr)
    if args.json:
        print(json.dumps(rows, indent=2))
        return
    print("\nNx: how many times faster Rain is (below 1.0x, Rain is slower).")


if __name__ == "__main__":
    main()
