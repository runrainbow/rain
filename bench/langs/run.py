#!/usr/bin/env python3
"""Rain against Rust and Go: compile time, CPU-heavy programs and
HTTP server throughput.

    bench/langs/run.py cpu      [--runs N] [--filter TEXT]
    bench/langs/run.py compile  [--runs N] [--filter TEXT] [--no-cold]
    bench/langs/run.py dev      [--runs N] [--filter TEXT] [--lines N,N]
    bench/langs/run.py http     [--trials N] [--seconds S]
    bench/langs/run.py all

Each part writes bench/results/langs-DATE-PART.json.

cpu: 15 programs (cpu/ and the eight Rain-vs-Rust ones in bench/), each in
all three languages (with levenshtein as github.com/bddicken/languages has it,
and levenshtein_tuned, the same work written for speed), checked to print
the same output, then run --runs times in rotation. Reports the median wall time and the peak memory.
Rust is built twice: plain, and with overflow checks, since Rain
always checks integer overflow.

compile: each program built --runs times, after an edit each time (its
lines shifted and a statement added), so every language compiles the
program again; each language's standard library stays as it normally is
after first use (precompiled or cached).
  build  rain build / rustc -C opt-level=3 / go build
  debug  rain build --fast / rustc -g / go build
  Also generated programs of --lines lines (default 2000,20000), the
  same functions in each language, since the 13 are too small for their
  compile times to differ much.
  cold   (once) the same optimized build with empty caches: Rain
         compiles its runtime and std too, Go its std; Rust ships its std
         precompiled.

dev: the loop an agent repeats, each step after an edit: type-check
(rain check / rustc --emit=metadata / go build, as Go has no types-only
check), run in each language's quick mode
(rain run, a native dev build / rustc -g, then the binary / go run),
and run the tests (rain test, a dev build / rustc --test,
then the binary / go test). On the
generated programs with one test per function, and on the five Benchmarks
Game programs at smaller sizes (DEV_SIZES), checked to print the same.
On the generated programs, also `rain dev`: "start", from launching it on
new code until the program runs, and "swap", from saving a one-function
edit to its message that it swapped the new code into the running
program.
The other languages have no equivalent: their nearest is run or test.

http: "Hello, World!" servers under a Go load generator (http/load) on the
same machine, keep-alive, 256 connections. Round "one core": Rain with
RAIN_THREADS=1, Go with GOMAXPROCS=1 and
Rust on tokio's single-threaded runtime. Round "all cores": each
language's default. The client gets 6 cores; in the all-cores round it, not the
servers, is the limit, so the round also reports requests per CPU-second
of the server.
"""
import argparse, datetime, json, os, platform, shutil, statistics, subprocess, sys, tempfile, time

HERE = os.path.dirname(os.path.abspath(__file__))
BENCH = os.path.dirname(HERE)
ROOT = os.path.dirname(BENCH)
RAIN = os.path.join(ROOT, "target", "release", "rain")
OUT = os.path.join(BENCH, "out", "langs")
RESULTS = os.path.join(BENCH, "results")
NEW = ["nbody", "spectral", "mandelbrot", "fannkuch", "binarytrees"]
OLD = ["fib", "loops", "arrays", "hash", "strings", "procs", "dyn", "vec2"]
LANGUAGES_REPO = ["levenshtein", "levenshtein_tuned"]
PROGRAMS = NEW + OLD + LANGUAGES_REPO
LANGS = ["rain", "rust", "go"]


def source(name, ext):
    """cpu/NAME.EXT, or bench/NAME.EXT for the eight older Rain and Rust ones."""
    p = os.path.join(HERE, "cpu", f"{name}.{ext}")
    return p if os.path.exists(p) else os.path.join(BENCH, f"{name}.{ext}")


EXT = {"rain": "rn", "rust": "rs", "go": "go"}


def build_cmd(lang, flavor, src, exe):
    if lang == "rain":
        return [RAIN, "build", src, "-o", exe] + (["--fast"] if flavor == "debug" else [])
    if lang == "rust":
        if flavor == "debug":
            return ["rustc", "-g", src, "-o", exe]
        if flavor == "checked":
            return ["rustc", "-C", "opt-level=3", "-C", "overflow-checks=on", src, "-o", exe]
        return ["rustc", "-C", "opt-level=3", src, "-o", exe]
    if lang == "go":
        return ["go", "build", "-o", exe, src]
    raise ValueError(lang)


def env_for(lang, cache=None):
    env = dict(os.environ)
    env["GOTOOLCHAIN"] = "local"
    env["GO111MODULE"] = "off"
    if cache:
        if lang == "rain":
            env["RAIN_CACHE_DIR"] = cache
        elif lang == "go":
            env["GOCACHE"] = cache
    return env


def run(cmd, env=None, cwd=None):
    """Runs cmd and fails the benchmark if it fails; p.elapsed is its time."""
    start = time.perf_counter()
    p = subprocess.run(cmd, env=env, cwd=cwd, capture_output=True, text=True)
    p.elapsed = time.perf_counter() - start
    if p.returncode != 0:
        sys.exit(f"failed: {' '.join(cmd)}\n{p.stdout}\n{p.stderr}")
    return p


def timed(cmd, env=None, cwd=None):
    return run(cmd, env, cwd).elapsed


def run_measured(exe):
    """Wall time and output of one run."""
    start = time.perf_counter()
    p = subprocess.Popen([exe], stdout=subprocess.PIPE, stderr=subprocess.PIPE)
    out, err = p.communicate()
    wall = time.perf_counter() - start
    if p.returncode != 0:
        sys.exit(f"{exe} failed: {err.decode()}")
    return wall, out.decode()


def peak_rss(exe):
    """Peak memory in bytes, from /usr/bin/time (-l on macOS, -v on Linux)."""
    if sys.platform == "darwin":
        p = subprocess.run(["/usr/bin/time", "-l", exe], capture_output=True, text=True)
        for line in p.stderr.splitlines():
            if "maximum resident set size" in line:
                return int(line.split()[0])
        return None
    p = subprocess.run(["/usr/bin/time", "-v", exe], capture_output=True, text=True)
    for line in p.stderr.splitlines():
        if "Maximum resident set size" in line:
            return int(line.split(":")[1]) * 1024
    return None


def machine():
    def sh(cmd):
        try:
            return subprocess.run(cmd, capture_output=True, text=True).stdout.strip()
        except OSError:
            return ""
    return {
        "date": datetime.datetime.now().isoformat(timespec="seconds"),
        "cpu": sh(["sysctl", "-n", "machdep.cpu.brand_string"]),
        "cores": os.cpu_count(),
        "os": platform.platform(),
        "rain": sh(["git", "-C", ROOT, "rev-parse", "--short", "HEAD"]),
        "rustc": sh(["rustc", "--version"]),
        "go": sh(["go", "version"]),
        "load": os.getloadavg()[0],
    }


def save(part, data, merge=False):
    """Writes the part's results; with merge, replaces only the rows with
    these names in today's file (for a run with --filter)."""
    os.makedirs(RESULTS, exist_ok=True)
    suffix = "-linux" if sys.platform.startswith("linux") else ""
    path = os.path.join(RESULTS, f"langs-{datetime.date.today().isoformat()}-{part}{suffix}.json")
    if merge and os.path.exists(path):
        names = {r["name"] for r in data}
        with open(path) as f:
            old = [r for r in json.load(f)["results"] if r["name"] not in names]
        data = old + data
    with open(path, "w") as f:
        json.dump({"machine": machine(), "results": data}, f, indent=2)
    print(f"saved {path}")


# --- cpu ---------------------------------------------------------------

def cpu(args):
    os.makedirs(OUT, exist_ok=True)
    names = [n for n in PROGRAMS if args.filter in n]
    variants = [v for v in [("rain", "build"), ("rust", "build"), ("rust", "checked"), ("go", "build")]
                if v[0] in LANGS]
    exes = {}
    for name in names:
        outputs = {}
        for lang, flavor in variants:
            label = lang if flavor == "build" else f"{lang}-{flavor}"
            exe = os.path.join(OUT, f"{name}-{label}")
            run(build_cmd(lang, flavor, source(name, EXT[lang]), exe), env_for(lang))
            exes[(name, label)] = exe
            outputs[label] = run([exe]).stdout
        if len(set(outputs.values())) != 1:
            sys.exit(f"{name}: outputs differ: {outputs}")
        print(f"{name}: built, outputs match", flush=True)
    labels = [l if f == "build" else f"{l}-{f}" for l, f in variants]
    times = {k: [] for k in exes}
    for r in range(args.runs):
        for name in names:
            # Rotate the order each round, so no language always runs first.
            order = labels[r % len(labels):] + labels[:r % len(labels)]
            for label in order:
                t, _ = run_measured(exes[(name, label)])
                times[(name, label)].append(t)
        print(f"round {r + 1}/{args.runs} done", flush=True)
    rows = []
    for name in names:
        row = {"name": name}
        for label in labels:
            row[label] = statistics.median(times[(name, label)])
            row[label + "-all"] = times[(name, label)]
            row[label + "-rss"] = peak_rss(exes[(name, label)])
        rows.append(row)
        print(f"{name:<12}" + "".join(f" {label}={row[label]:.3f}s" for label in labels), flush=True)
    # A run of some programs (--filter) keeps the others' rows in today's file.
    save("cpu", rows, merge=bool(args.filter))


# --- compile -----------------------------------------------------------

HTTP_SRC = {
    "rain": os.path.join(HERE, "http", "rain", "server.rn"),
    "go": os.path.join(HERE, "http", "go", "server.go"),
}


def edited(lang, text, r):
    """The program with its lines shifted by r + 2 and, where the language
    allows a top-level statement, one more statement, so it compiles again."""
    if lang == "rain":
        return "# run %d\n" % r * (r + 2) + text + f"\nputs {r}\n"
    if lang == "go":
        return "// run %d\n" % r * (r + 2) + text + f"\nfunc extra{r}() int {{ return {r} }}\n"
    return "// run %d\n" % r * (r + 2) + text + f"\n#[allow(dead_code)]\nfn extra{r}() -> i64 {{ {r} }}\n"


def compile_row(name, srcs, runs, cold):
    """Build each language's program once, then time `runs` edit-and-build
    rounds per flavor. Every round builds each language once, in a rotating
    order, so load on the machine falls on all languages alike."""
    langs = list(srcs)
    works = {lang: tempfile.mkdtemp(prefix=f"{name}-{lang}-", dir=OUT) for lang in langs}
    try:
        copy = {lang: os.path.join(works[lang], "prog." + EXT[lang]) for lang in langs}
        exe = {lang: os.path.join(works[lang], "prog") for lang in langs}
        text = {lang: open(srcs[lang]).read() for lang in langs}
        result = {lang: {} for lang in langs}
        for flavor in ["build", "debug"]:
            # One build first, so std is cached as it is after first use.
            for lang in langs:
                with open(copy[lang], "w") as f:
                    f.write(text[lang])
                run(build_cmd(lang, flavor, copy[lang], exe[lang]), env_for(lang), cwd=works[lang])
            ts = {lang: [] for lang in langs}
            for r in range(runs):
                for lang in langs[r % len(langs):] + langs[:r % len(langs)]:
                    with open(copy[lang], "w") as f:
                        f.write(edited(lang, text[lang], r + (100 if flavor == "debug" else 0)))
                    ts[lang].append(timed(build_cmd(lang, flavor, copy[lang], exe[lang]), env_for(lang),
                                          cwd=works[lang]))
            for lang in langs:
                result[lang][flavor] = statistics.median(ts[lang])
                result[lang][flavor + "-all"] = ts[lang]
        if cold:
            for lang in langs:
                cache = tempfile.mkdtemp(dir=works[lang])
                with open(copy[lang], "w") as f:
                    f.write(text[lang])
                result[lang]["cold"] = timed(build_cmd(lang, "build", copy[lang], exe[lang]),
                                             env_for(lang, cache), cwd=works[lang])
        return result
    finally:
        for work in works.values():
            shutil.rmtree(work, ignore_errors=True)


def compile_rust_server(runs):
    """The Rust server with cargo (its crates already built), after an edit."""
    crate = os.path.join(HERE, "http", "rust")
    main = os.path.join(crate, "src", "main.rs")
    text = open(main).read()
    result = {}
    try:
        for flavor, flags in [("build", ["--release"]), ("debug", [])]:
            run(["cargo", "build", "--quiet"] + flags, cwd=crate)
            ts = []
            for r in range(runs):
                with open(main, "w") as f:
                    f.write(edited("rust", text, r + (100 if flavor == "debug" else 0)))
                ts.append(timed(["cargo", "build", "--quiet"] + flags, cwd=crate))
            result[flavor] = statistics.median(ts)
            result[flavor + "-all"] = ts
    finally:
        with open(main, "w") as f:
            f.write(text)
    return result


def generate(lines):
    """A program of about `lines` lines in each language (compile.py's
    generator, plus Go): many small functions with a loop, a branch, an
    array and string interpolation, all called from main. Returns the
    sources by language."""
    n = max(1, lines // 18)
    rn, rs, go = [], [], []
    for i in range(n):
        body = f"""  total = 0_i64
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
"""
        rn.append(f"def f{i}(n : Int64) : Int64\n" + body)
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
    calls = "".join(f"sum += f{i}(10)\n" for i in range(n))
    rn.append("sum = 0_i64\n" + calls + "puts sum\n")
    rs.append("fn main() {\n    let mut sum: i64 = 0;\n"
              + "".join(f"    sum += f{i}(10);\n" for i in range(n)) + "    println!(\"{}\", sum);\n}\n")
    go.insert(0, "package main\n\nimport \"fmt\"\n")
    go.append("func main() {\n\tvar sum int64 = 0\n" + "".join(f"\tsum += f{i}(10)\n" for i in range(n))
              + "\tfmt.Println(sum)\n}\n")
    return {"rain": "\n".join(rn), "rust": "\n".join(rs), "go": "\n".join(go)}


def compile_(args):
    os.makedirs(OUT, exist_ok=True)
    rows = []
    for lines in [int(x) for x in args.lines.split(",") if x]:
        name = f"gen{lines}"
        if args.filter not in name:
            continue
        gen = os.path.join(OUT, "gen")
        os.makedirs(gen, exist_ok=True)
        row, outputs = {"name": name, "lines": lines}, {}
        for lang, text in generate(lines).items():
            if lang not in LANGS:
                continue
            src = os.path.join(gen, f"{name}.{EXT[lang]}")
            with open(src, "w") as f:
                f.write(text)
            exe = os.path.join(gen, f"{name}-{lang}")
            run(build_cmd(lang, "build", src, exe), env_for(lang))
            outputs[lang] = run([exe]).stdout
        if len(set(outputs.values())) != 1:
            sys.exit(f"{name}: outputs differ: {outputs}")
        row.update(compile_row(name, {lang: os.path.join(gen, f"{name}.{EXT[lang]}") for lang in LANGS},
                               args.runs, not args.no_cold))
        rows.append(row)
        print(f"{name:<12}" + "".join(f" {l}={row[l]['build']:.2f}s/{row[l]['debug']:.2f}s" for l in LANGS), flush=True)
    for name in [n for n in PROGRAMS if args.filter in n]:
        row = {"name": name}
        row.update(compile_row(name, {lang: source(name, EXT[lang]) for lang in LANGS}, args.runs,
                               not args.no_cold))
        rows.append(row)
        print(f"{name:<12}" + "".join(f" {l}={row[l]['build']:.2f}s/{row[l]['debug']:.2f}s" for l in LANGS), flush=True)
    if args.filter in "http-server":
        row = {"name": "http-server"}
        row.update(compile_row("http", {l: HTTP_SRC[l] for l in ["rain", "go"]},
                               args.runs, False))
        row["rust"] = compile_rust_server(args.runs)
        rows.append(row)
        print("http-server " + "".join(f" {l}={row[l]['build']:.2f}s/{row[l]['debug']:.2f}s" for l in LANGS), flush=True)
    save("compile", rows, merge=bool(args.filter))


# --- dev loop ----------------------------------------------------------

# The five Benchmarks Game programs at sizes the interpreter could run:
# (pattern, replacement) on each language's source.
DEV_SIZES = {
    "nbody": (r"10_000_000", "100_000"),
    "spectral": (r"\b3000\b", "400"),
    "mandelbrot": (r"\b4000\b", "500"),
    "fannkuch": (r"\b11\b", "9"),
    "binarytrees": (r"(?<![\d_.])18(?!\d)", "12"),
}
DEV_VARIANTS = ["Rain", "Rust", "Go"]


def expected(i):
    """What generated function f{i}(10) returns (see generate)."""
    total = 0
    for j in range(10):
        total = total + j * (i % 7 + 1) if j % 3 == i % 3 else total - 1
    return total + len(f"v{total}") + 10


def gen_tests(lines):
    """Tests for generate(lines)'s functions, one each: Rain and Rust in
    the program's file, Go in its own."""
    n = max(1, lines // 18)
    want = [expected(i) for i in range(n)]
    rain = "".join(f'\ntest "f{i}" do\n  assert_eq(f{i}(10), {w})\nend\n' for i, w in enumerate(want))
    rust = ("\n#[cfg(test)]\nmod tests {\n    use super::*;\n"
            + "".join(f"    #[test]\n    fn t{i}() {{ assert_eq!(f{i}(10), {w}); }}\n" for i, w in enumerate(want)) + "}\n")
    go = ('package main\n\nimport "testing"\n\n'
          + "".join(f"func TestF{i}(t *testing.T) {{\n\tif f{i}(10) != {w} {{\n\t\tt.Fatal({i})\n\t}}\n}}\n\n"
                    for i, w in enumerate(want)))
    return {"rain": rain, "rust": rust, "go": go}


def go_version():
    """The installed Go's language version (1.27 on the Mac, 1.26 in the VM)."""
    v = subprocess.run(["go", "env", "GOVERSION"], capture_output=True, text=True).stdout.strip()
    parts = v.removeprefix("go").split(".")
    return ".".join(parts[:2]) if len(parts) >= 2 else "1.21"


def dev_steps(variant, work, has_tests):
    """Each step's commands (run in order, timed together) for a variant,
    in a work folder holding prog.EXT (and Go's go.mod and tests)."""
    exe = os.path.join(work, "p")
    if variant == "Rain":
        # `rain run` and `rain test` build the dev flavor (the interpreter
        # was removed on 2026-11-01).
        steps = {"check": [[RAIN, "check", "prog.rn"]], "run": [[RAIN, "run", "prog.rn"]],
                 "test": [[RAIN, "test", "prog.rn"]]}
    elif variant == "Rust":
        steps = {"check": [["rustc", "--emit=metadata", "-o", os.path.join(work, "p.rmeta"), "prog.rs"]],
                 "run": [["rustc", "-g", "prog.rs", "-o", exe], [exe]],
                 "test": [["rustc", "-g", "--test", "prog.rs", "-o", exe + "-test"], [exe + "-test", "-q"]]}
    else:
        steps = ({"check": [["go", "build", "-o", os.devnull, "."]], "run": [["go", "run", "."]], "test": [["go", "test", "."]]}
                 if has_tests else {"check": [["go", "build", "-o", os.devnull, "prog.go"]], "run": [["go", "run", "prog.go"]]})
    if not has_tests:
        steps.pop("test", None)
    return steps


def dev_env(variant, has_tests):
    lang = "go" if variant == "Go" else "rain"
    env = env_for(lang)
    if variant == "Go" and has_tests:
        env["GO111MODULE"] = "on"
    return env


def body_edit(text, r):
    """The program with one function body changed and its result kept: f0's
    `total -= 1` gains `r + 1` terms of `+ 0`, so each edit changes the
    function's length and moves every function after it, as most edits do."""
    return text.replace("total -= 1", "total -= 1" + " + 0" * (r + 1), 1)


def lines_of(stream, q):
    for line in stream:
        q.put(line)


def dev_start(cmd, work, text, env, shift):
    """Starts `rain dev` on the program (its lines shifted, so it's new code),
    kept running by a loop at the end. Returns the process, its output
    queues, the text and the seconds until the program printed "ready"."""
    import queue, threading
    prog = os.path.join(work, "prog.rn")
    base = "# start %d\n" % shift * shift + text + '\nputs "ready"\nwhile true\n  _ = sleep(50.milliseconds)\nend\n'
    with open(prog, "w") as f:
        f.write(base)
    start = time.perf_counter()
    p = subprocess.Popen(cmd + ["prog.rn"], cwd=work, env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                         text=True, start_new_session=True)
    out, err = queue.Queue(), queue.Queue()
    threading.Thread(target=lines_of, args=(p.stdout, out), daemon=True).start()
    threading.Thread(target=lines_of, args=(p.stderr, err), daemon=True).start()
    deadline = time.time() + 300
    while True:
        line = out.get(timeout=max(1, deadline - time.time()))
        if line.strip() == "ready":
            return p, out, err, base, time.perf_counter() - start


def dev_stop(p):
    import signal
    os.killpg(p.pid, signal.SIGTERM)
    p.wait()


def dev_swap(cmd, work, text, runs, env):
    """Seconds from launching `rain dev` until the program runs ("start", on
    new code each time), and from saving a one-body edit to `rain dev:
    swapped` ("swap", after one untimed swap: the first patch sets up LLVM)."""
    starts = []
    for k in range(runs - 1):
        p, _, _, _, t = dev_start(cmd, work, text, env, 600 + k)
        starts.append(t)
        dev_stop(p)
    p, out, err, base, t = dev_start(cmd, work, text, env, 600 + runs)
    starts.append(t)
    prog = os.path.join(work, "prog.rn")
    try:
        ts = []
        for r in range(runs + 1):
            time.sleep(0.3)
            while not err.empty():
                err.get()
            start = time.perf_counter()
            with open(prog, "w") as f:
                f.write(body_edit(base, r))
            while True:
                line = err.get(timeout=120)
                if "swapped" in line:
                    break
                if "restart" in line or "error" in line:
                    sys.exit(f"rain dev didn't swap: {line}")
            if r > 0:
                ts.append(time.perf_counter() - start)
        return starts, ts
    finally:
        dev_stop(p)


def dev_one(name, sources, tests, runs):
    """Median seconds for each variant and step, after an edit each time."""
    row = {"name": name}
    for variant in DEV_VARIANTS:
        lang = {"Rain": "rain", "Rust": "rust", "Go": "go"}[variant]
        work = tempfile.mkdtemp(prefix=f"dev-{name}-{lang}-", dir=OUT)
        try:
            prog = os.path.join(work, "prog." + EXT[lang])
            text = sources[lang] + (tests[lang] if tests and lang in ("rain", "rust") else "")
            if tests and lang == "go":
                with open(os.path.join(work, "prog_test.go"), "w") as f:
                    f.write(tests["go"])
                with open(os.path.join(work, "go.mod"), "w") as f:
                    f.write(f"module gen\n\ngo {go_version()}\n")
            env = dev_env(variant, bool(tests))
            steps = dev_steps(variant, work, bool(tests))
            row[variant] = {}
            for step, cmds in steps.items():
                with open(prog, "w") as f:
                    f.write(text)
                for c in cmds:  # once untimed, so caches are as after first use
                    run(c, env, cwd=work)
                ts = []
                for r in range(runs):
                    with open(prog, "w") as f:
                        f.write(edited(lang, text, r + {"check": 200, "run": 300, "test": 400}[step]))
                    ts.append(sum(run(c, env, cwd=work).elapsed for c in cmds))
                row[variant][step] = statistics.median(ts)
                row[variant][step + "-all"] = ts
            if lang == "rain" and tests:
                # rain dev swaps an edited body into the running program.
                cmd = [RAIN, "dev"]
                starts, ts = dev_swap(cmd, work, sources["rain"], runs, env)
                row[variant]["start"] = statistics.median(starts)
                row[variant]["start-all"] = starts
                row[variant]["swap"] = statistics.median(ts)
                row[variant]["swap-all"] = ts
        finally:
            shutil.rmtree(work, ignore_errors=True)
    print(f"{name:<12}" + "".join(
        f" {v}=" + "/".join(f"{row[v][s]:.3f}" for s in ["check", "run", "test", "start", "swap"] if s in row[v]) for v in DEV_VARIANTS), flush=True)
    return row


def dev(args):
    import re
    os.makedirs(OUT, exist_ok=True)
    rows = []
    for lines in [int(x) for x in args.lines.split(",") if x]:
        name = f"gen{lines}"
        if args.filter in name:
            rows.append(dev_one(name, generate(lines), gen_tests(lines), args.runs))
    for name, (pat, repl) in DEV_SIZES.items():
        if args.filter not in name:
            continue
        sources = {lang: re.sub(pat, repl, open(source(name, EXT[lang])).read()) for lang in LANGS}
        outputs = set()
        for lang in LANGS:
            work = tempfile.mkdtemp(dir=OUT)
            src = os.path.join(work, "prog." + EXT[lang])
            with open(src, "w") as f:
                f.write(sources[lang])
            exe = os.path.join(work, "p")
            run(build_cmd(lang, "build", src, exe), env_for(lang))
            outputs.add(run([exe]).stdout)
            shutil.rmtree(work, ignore_errors=True)
        if len(outputs) != 1:
            sys.exit(f"{name} at dev size: outputs differ: {outputs}")
        rows.append(dev_one(name, sources, None, args.runs))
    save("dev", rows, merge=bool(args.filter))


# --- http --------------------------------------------------------------

SERVERS = {
    "rain": (8091, lambda: [os.path.join(OUT, "http-rain")]),
    "go": (8092, lambda: [os.path.join(OUT, "http-go")]),
    "rust": (8094, lambda: [os.path.join(OUT, "http-rust"), "8094"]),
}


def cpu_seconds(pid):
    """User plus system CPU time of a running process: /proc on Linux (ps
    there rounds to whole seconds), ps on macOS."""
    if os.path.exists(f"/proc/{pid}/stat"):
        with open(f"/proc/{pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        return (int(fields[11]) + int(fields[12])) / os.sysconf("SC_CLK_TCK")
    out = subprocess.run(["ps", "-o", "time=", "-p", str(pid)], capture_output=True, text=True).stdout.strip()
    if not out:
        return 0.0
    parts = out.replace("-", ":").split(":")
    secs = 0.0
    for p in parts:
        secs = secs * 60 + float(p)
    return secs


def memory(pid):
    """(current, peak) memory of a running process in bytes.

    macOS: the physical footprint and its lifetime peak (proc_pid_rusage), what
    Activity Monitor shows. ps's RSS leaves out compressed and swapped pages, so
    it understates a server whose idle buffers got compressed.
    Linux: VmRSS and VmHWM from /proc."""
    if sys.platform == "darwin":
        import ctypes
        lib = ctypes.CDLL("/usr/lib/libproc.dylib")
        buf = (ctypes.c_uint64 * 64)()  # rusage_info_v4: a 16-byte uuid, then 64-bit fields
        if lib.proc_pid_rusage(ctypes.c_int(pid), ctypes.c_int(4), ctypes.byref(buf)) != 0:
            return (0, 0)
        u = buf[2:]
        return (u[7], u[28])  # ri_phys_footprint, ri_lifetime_max_phys_footprint
    vals = {}
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            k, _, v = line.partition(":")
            if k in ("VmRSS", "VmHWM"):
                vals[k] = int(v.split()[0]) * 1024
    return (vals.get("VmRSS", 0), vals.get("VmHWM", 0))


def build_servers():
    os.makedirs(OUT, exist_ok=True)
    h = os.path.join(HERE, "http")
    run([RAIN, "build", HTTP_SRC["rain"], "-o", os.path.join(OUT, "http-rain")])
    run(["go", "build", "-o", os.path.join(OUT, "http-go"), HTTP_SRC["go"]], env_for("go"))
    run(["cargo", "build", "--release", "--quiet"], cwd=os.path.join(h, "rust"))
    shutil.copy(os.path.join(h, "rust", "target", "release", "server"), os.path.join(OUT, "http-rust"))
    run(["go", "build", "-o", os.path.join(OUT, "load"), os.path.join(h, "load", "main.go")], env_for("go"))


def one_load(lang, round_name, seconds):
    port, cmd = SERVERS[lang]
    cmd = cmd()
    env = dict(os.environ)
    if round_name == "one core":
        env["RAIN_THREADS"] = "1"
        env["GOMAXPROCS"] = "1"
        if lang == "rust":
            cmd = cmd + ["1"]
    server = subprocess.Popen(cmd, env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        for _ in range(50):
            if subprocess.run(["curl", "-s", "-o", "/dev/null", f"http://127.0.0.1:{port}/"]).returncode == 0:
                break
            time.sleep(0.1)
        warmup = 2
        client_env = dict(os.environ, GOMAXPROCS="6")
        client = subprocess.Popen([os.path.join(OUT, "load"), "-addr", f"127.0.0.1:{port}", "-c", "256",
                                   "-d", f"{seconds}s", "-warmup", f"{warmup}s"],
                                  env=client_env, stdout=subprocess.PIPE, text=True)
        time.sleep(warmup)
        cpu0 = cpu_seconds(server.pid)
        # Memory is read halfway through the load: at the end, the client's
        # connections are closing and some servers have already given memory back.
        time.sleep(seconds / 2)
        mem, _ = memory(server.pid)
        time.sleep(seconds / 2)
        cpu1 = cpu_seconds(server.pid)
        _, peak = memory(server.pid)
        out, _ = client.communicate()
        res = json.loads(out)
        res["server_cpu_s"] = cpu1 - cpu0
        res["rps_per_cpu"] = res["requests"] / res["server_cpu_s"] if res["server_cpu_s"] > 0 else None
        res["server_mem"] = mem
        res["server_mem_peak"] = peak
        return res
    finally:
        server.terminate()
        server.wait()


def http(args):
    build_servers()
    rows = []
    for round_name in ["one core", "all cores"]:
        langs = LANGS
        trials = {l: [] for l in langs}
        for t in range(args.trials):
            for lang in langs[t % len(langs):] + langs[:t % len(langs)]:
                res = one_load(lang, round_name, args.seconds)
                trials[lang].append(res)
                print(f"{round_name} trial {t + 1} {lang}: {res['rps']:.0f} req/s, p99 {res['p99_ms']} ms, "
                      f"{res['server_cpu_s']:.1f} CPU s, errors {res['errors']}", flush=True)
        for lang in langs:
            ts = sorted(trials[lang], key=lambda x: x["rps"])
            mid = ts[len(ts) // 2]
            rows.append({"round": round_name, "lang": lang, **mid, "trials_rps": [x["rps"] for x in trials[lang]]})
    save("http", rows)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("part", choices=["cpu", "compile", "dev", "http", "all"])
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--trials", type=int, default=3)
    ap.add_argument("--seconds", type=int, default=10)
    ap.add_argument("--filter", default="")
    ap.add_argument("--no-cold", action="store_true")
    ap.add_argument("--lines", default="2000,20000", help="sizes of the generated programs for compile")
    args = ap.parse_args()
    if not os.path.exists(RAIN):
        run(["cargo", "build", "--release", "-p", "rain_driver"], cwd=ROOT)
    for part, fn in [("cpu", cpu), ("compile", compile_), ("dev", dev), ("http", http)]:
        if args.part in (part, "all"):
            if part in ("compile", "dev"):
                args.runs = min(args.runs, 3) if args.part == "all" else args.runs
            fn(args)


if __name__ == "__main__":
    main()
