#!/usr/bin/env python3
"""Turns a day's bench/results/langs-DATE-{cpu,compile,dev,http}.json into the
flat row files the results page reads (one row per program, language and
measure), in OUT_DIR.

    bench/langs/datasets.py DATE OUT_DIR
"""
import json, os, sys

HERE = os.path.dirname(os.path.abspath(__file__))
RESULTS = os.path.join(os.path.dirname(HERE), "results")
NAMES = {"rain": "Rain", "rust": "Rust", "rust-checked": "Rust, overflow checks", "go": "Go"}
NEW = ["nbody", "spectral", "mandelbrot", "fannkuch", "binarytrees"]
LANGUAGES_REPO = ["levenshtein", "levenshtein_tuned"]
TITLES = {"nbody": "n-body", "spectral": "spectral-norm", "fannkuch": "fannkuch-redux", "binarytrees": "binary-trees",
          "levenshtein": "Levenshtein", "levenshtein_tuned": "Levenshtein, tuned",
          "http-server": "HTTP server", "gen2000": "2,000 lines", "gen20000": "20,000 lines"}


def load(date, part):
    with open(os.path.join(RESULTS, f"langs-{date}-{part}.json")) as f:
        return json.load(f)


def cpu_rows(cpu):
    rows = []
    for r in cpu["results"]:
        for key, lang in NAMES.items():
            if key not in r:
                continue
            rows.append({"program": TITLES.get(r["name"], r["name"]),
                         "suite": ("Benchmarks Game" if r["name"] in NEW else
                                   "languages repo" if r["name"] in LANGUAGES_REPO else "Rain's own"),
                         "language": lang, "seconds": round(r[key], 4),
                         "peak_mb": round(r[key + "-rss"] / 2**20, 1),
                         "runs": len(r[key + "-all"])})
    return rows


def compile_rows(comp):
    rows = []
    for r in comp["results"]:
        kind = ("Generated" if r["name"].startswith("gen") else
                "HTTP server" if r["name"] == "http-server" else "Benchmark program")
        for key in ["rain", "rust", "go"]:
            for build, label in [("build", "Optimized"), ("debug", "Debug"), ("cold", "Cold, empty caches")]:
                if build in r.get(key, {}):
                    rows.append({"program": TITLES.get(r["name"], r["name"]), "kind": kind,
                                 "language": NAMES[key], "build": label, "seconds": round(r[key][build], 4)})
    return rows


# Rain's interpreter isn't charted (it is to be removed). Results from before
# 2026-10-31's change have it as "Rain" and native as "Rain, native"; only
# "check" (the checker, not the interpreter) is kept of the former.
MODES = {
    ("Rain", "check"): "rain check",
    ("Rain, native", "run"): "rain run --fast", ("Rain, native", "test"): "rain test --release",
    ("Rain, native", "start"): "rain dev: start", ("Rain, native", "swap"): "rain dev: edit swapped in",
    ("Rust", "check"): "rustc --emit=metadata", ("Rust", "run"): "rustc -g, then run",
    ("Rust", "test"): "rustc --test, then run", ("Go", "check"): "go build", ("Go", "run"): "go run",
    ("Go", "test"): "go test",
}


def dev_rows(dev):
    rows = []
    for r in dev["results"]:
        kind = "Generated" if r["name"].startswith("gen") else "Benchmark program, smaller size"
        old_format = "Rain, native" in r
        for variant in ["Rain", "Rain, native", "Rust", "Go"]:
            for step, secs in r.get(variant, {}).items():
                if step.endswith("-all"):
                    continue
                key = (variant if old_format or variant != "Rain" or step == "check" else "Rain, native", step)
                if key not in MODES:
                    continue
                rows.append({"program": TITLES.get(r["name"], r["name"]), "kind": kind,
                             "language": "Rain" if variant.startswith("Rain") else variant,
                             "mode": MODES[key], "step": step, "seconds": round(secs, 4)})
    return rows


def main():
    date, out = sys.argv[1], sys.argv[2]
    os.makedirs(out, exist_ok=True)
    parts = {"cpu": cpu_rows, "compile": compile_rows, "dev": dev_rows, "http": http_rows}
    for part, rows_of in parts.items():
        write(out, f"{part}.json", rows_of(load(date, part)))
        # Linux results (a Lima VM), when there are any.
        if os.path.exists(os.path.join(RESULTS, f"langs-{date}-{part}-linux.json")):
            write(out, f"{part}-linux.json", rows_of(load(date, f"{part}-linux")))
    print(json.dumps({p: load(date, p)["machine"] for p in parts}, indent=1))


def http_rows(http):
    rows = []
    for r in http["results"]:
        if r["lang"] not in NAMES:
            continue
        rows.append({"round": "One core" if r["round"] == "one core" else "All cores",
                     "language": NAMES[r["lang"]], "requests_per_s": round(r["rps"]),
                     "p50_ms": r["p50_ms"], "p99_ms": r["p99_ms"],
                     "requests_per_cpu_s": round(r["rps_per_cpu"]),
                     "server_mb": round(r.get("server_mem_peak", r.get("server_rss", 0)) / 2**20, 1),
                     "server_cpu_s": round(r["server_cpu_s"], 1), "errors": r["errors"]})
    return rows


def write(out, name, rows):
    with open(os.path.join(out, name), "w") as f:
        json.dump(rows, f, indent=1)
    print(f"{name}: {len(rows)} rows")


main()
