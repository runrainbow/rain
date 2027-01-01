"""Runs tests/run-pass on binaries linked from objects the port made
(self-hosting stage 4, until the port builds programs itself in stage 5).

    python3 selfhost/compare/runpass.py WORKDIR release|dev [FILTER]

Needs target/debug/rain (for `dump input`) and the port's
selfhost/driver/bin/rain (or PORT=...); JOBS=N tests at a time.

For each test: the Rust compiler's `dump input` listing, the port's `dump
obj --all-drops` (objects kept in a cache by IR hash), the runtime
compiled as native.rs compiles it, a link as native.rs links a program,
then the binary is run from tests/ as compiletest runs `rain run` and its
stdout, stderr and exit code are checked against the expectations.
"""
import os, re, subprocess, sys, concurrent.futures as cf
REPO = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
RAIN = REPO + "/target/debug/rain"
PORT = os.environ.get("PORT", REPO + "/selfhost/driver/bin/rain")
WORK = sys.argv[1]
FLAVOR = sys.argv[2]  # release or dev
FILTER = sys.argv[3] if len(sys.argv) > 3 else ""
release = FLAVOR == "release"
objs = os.path.join(WORK, "objects"); os.makedirs(objs, exist_ok=True)
bins = os.path.join(WORK, "bin-" + FLAVOR); os.makedirs(bins, exist_ok=True)
rt = os.path.join(WORK, "rt-%s.o" % FLAVOR)
if not os.path.exists(rt):
    args = ["cc", "-std=c11", "-O2", "-c", "-ffunction-sections", "-fdata-sections", "-fPIC", "-funwind-tables"]
    if not release:
        args.append("-DRAIN_CHECK_LOCKS=1")
    subprocess.run(args + [REPO + "/runtime/rain_rt.c", "-o", rt], check=True)
tests_root = REPO + "/tests"
cases = []
for d, dirs, files in os.walk(tests_root + "/run-pass"):
    dirs[:] = sorted(x for x in dirs if x != "auxiliary")
    for f in sorted(files):
        if f.endswith(".rn"):
            cases.append(os.path.relpath(os.path.join(d, f), tests_root))
cases = [c for c in cases if FILTER in c]

def directives(path):
    exit_code, env, timeout = 0, {}, 20
    for line in open(os.path.join(tests_root, path)):
        if not line.startswith("#"):
            break
        m = re.match(r"# exit-code: (\d+)", line)
        if m: exit_code = int(m.group(1))
        m = re.match(r"# env: (\w+)=(.*)", line)
        if m: env[m.group(1)] = m.group(2).strip()
        m = re.match(r"# timeout: (\d+)", line)
        if m: timeout = int(m.group(1))
    return exit_code, env, timeout

def one(path):
    exit_code, extra, timeout = directives(path)
    env = dict(os.environ); env.update(extra)
    name = path.replace("/", "_")[:-3]
    lst = os.path.join(bins, name + ".lst")
    with open(lst, "w") as f:
        r = subprocess.run([RAIN, "dump", "input", path], cwd=tests_root, stdout=f, stderr=subprocess.PIPE, env=env)
    if r.returncode != 0:
        return path, "FAIL", "dump input: " + r.stderr.decode()[:300]
    penv = dict(env); penv["RAIN_PORT_OBJECTS"] = objs
    args = [PORT, "dump", "obj", "--all-drops", "--input", lst, path]
    if release: args.insert(3, "--release")
    r = subprocess.run(args, cwd=tests_root, capture_output=True, env=penv)
    if r.returncode != 0 or b"\nerror " in r.stdout:
        return path, "FAIL", "port dump obj: " + (r.stderr.decode() + r.stdout.decode()[-300:])[:600]
    files, link = [], []
    for line in r.stderr.decode().splitlines():
        if line.startswith("object "): files.append(line[7:])
        elif line.startswith("link "): link.append(line[5:])
    exe = os.path.join(bins, name)
    largs = ["cc", "-o", exe] + files + [rt]
    mac = sys.platform == "darwin"
    if release:
        largs += ["-Wl,-dead_strip", "-Wl,-dead_strip_dylibs"] if mac else ["-Wl,--gc-sections", "-Wl,--as-needed"]
    elif not mac:
        largs.append("-rdynamic")
    largs += link + ["-lm", "-lpthread"]
    r = subprocess.run(largs, capture_output=True)
    if r.returncode != 0:
        return path, "FAIL", "link: " + r.stderr.decode()[:600]
    try:
        r = subprocess.run([exe], cwd=tests_root, stdin=subprocess.DEVNULL, capture_output=True, env=env, timeout=timeout)
    except subprocess.TimeoutExpired:
        return path, "FAIL", "timed out"
    base = os.path.join(tests_root, path[:-3])
    want_out = open(base + ".stdout", "rb").read() if os.path.exists(base + ".stdout") else b""
    problems = []
    if r.returncode != exit_code: problems.append("exit %d, expected %d" % (r.returncode, exit_code))
    if r.stdout != want_out: problems.append("stdout differs")
    if os.path.exists(base + ".stderr") and r.stderr != open(base + ".stderr", "rb").read(): problems.append("stderr differs")
    if problems:
        return path, "FAIL", "; ".join(problems) + "\n" + r.stderr.decode()[:400]
    return path, "ok", ""

jobs = int(os.environ.get("JOBS", "6"))
fails = 0
with cf.ThreadPoolExecutor(jobs) as ex:
    for path, status, msg in ex.map(one, cases):
        print(status, path, flush=True)
        if status != "ok":
            fails += 1
            print("   ", msg.replace("\n", "\n    "), flush=True)
print("%d tests, %d failed" % (len(cases), fails))
