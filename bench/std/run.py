#!/usr/bin/env python3
"""Times parts of Rain's standard library against Go's.

    python3 bench/std/run.py                      # build, 5 runs each, print
    python3 bench/std/run.py --rain PATH          # with another compiler
    python3 bench/std/run.py --also NAME=BINARY   # also a built bench.rn
    python3 bench/std/run.py --tasks csv,get_big  # only these
    python3 bench/std/run.py --save FILE.json     # keep the results
    python3 bench/std/run.py --quick              # one short run, to test this

The programs take turns on each task, so a busy moment hits them all, and
each must print the same checksum. Seconds are wall time inside the
program, without making its input; processor time and peak memory are the
whole program's. The HTTP client tasks fetch from a small Go server
(server/) on this machine, the same for all.
"""

import argparse
import datetime
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))  # the TLS tasks read tests/fixtures/tls
sys.path.insert(0, os.path.join(os.path.dirname(HERE), "langs"))
import run as langs  # noqa: E402  (how Go is run)

# Rounds: chosen so the slowest takes about half a second.
TASKS = {
    "csv": 20,
    "csv_quoted": 20,
    "csv_build": 8,
    "uri_parse": 400_000,
    "uri_text": 1_600_000,
    "uri_resolve": 400_000,
    "escape": 1_600_000,
    "unescape": 1_600_000,
    "form_read": 320_000,
    "form_write": 480_000,
    "cookies_read": 80_000,
    "cookie_write": 320_000,
    "set_cookie_read": 160_000,
    "get_small": 8_000,
    "get_big": 24,
    "get_chunked": 80,
    "json_parse": 40,
    "json_write": 100,
    "json_struct_read": 60,
    "json_struct_write": 150,
    "json_quote": 60_000,
    "log_line": 80_000,
    "log_off": 20_000_000,
    "options": 100_000,
    "uuid_text": 800_000,
    "uuid_v4": 400_000,
    "scanner": 40,
    "bits_sieve": 30,
    "bits_words": 20,
    "deque_queue": 40_000_000,
    "deque_words": 8_000_000,
    "levenshtein": 1_000_000,
    "levenshtein_long": 150,
    "isqrt": 10_000_000,
    "yaml_parse": 15,
    "yaml_write": 40,
    "yaml_struct_read": 20,
    "yaml_struct_write": 40,
    "gzip_pack": 40,
    "gzip_unpack": 200,
    "gzip_small": 8_000,
    "gzip_stream": 200,
    "zip_write": 40,
    "zip_read": 100,
    "big_parse": 20_000,
    "big_parse_long": 40,
    "big_text": 20_000,
    "big_text_long": 8,
    "big_hex": 12_000,
    "big_small": 2_000_000,
    "big_add": 300,
    "big_mul": 600_000,
    "big_mul_mid": 10_000,
    "big_mul_long": 6,
    "big_div": 400_000,
    "big_div_long": 100,
    "big_modpow": 200,
    "big_gcd": 800,
    "big_factorial": 150,
    "big_pow": 250,
    "big_isqrt": 5_000,
    "big_pi": 10,
    "decimal_text": 600_000,
    "decimal_invoice": 400_000,
    "decimal_div": 40_000,
    "decimal_compare": 2_000_000,
    "rational_small": 400_000,
    "rational_sum": 20,
    "bcrypt": 8,
    "pbkdf2": 40,
    "same_secret": 4_000_000,
    "tls_handshake": 400,
    "tls_bulk": 8_000,
    "tls_echo": 10_000,
    "oauth_url": 400_000,
    "oauth_token": 300_000,
    "file_small": 4_000,
    "file_lines": 50,
    "file_gets": 30,
    "file_copy": 50,
    "dir_glob": 80,
    "path_text": 1_000_000,
    "glob_match": 1_000_000,
    "io_lines": 30,
    "time_parts": 6_000_000,
    "time_zone": 1_500_000,
    "time_wall": 1_500_000,
    "time_shift": 4_000_000,
    "zone_load": 10_000,
    "process_run": 300,
    "env_read": 4_000_000,
}

# What Go's standard library has nothing for.
NOT_GO = {"uuid_text", "uuid_v4", "scanner", "bits_sieve", "bits_words", "deque_queue",
          "deque_words", "levenshtein", "levenshtein_long", "isqrt",
          "yaml_parse", "yaml_write", "yaml_struct_read", "yaml_struct_write",
          "decimal_text", "decimal_invoice", "decimal_div", "decimal_compare",
          "bcrypt", "oauth_url", "oauth_token", "path_text", "glob_match", "time_shift"}


def once(binary, task, rounds, port):
    with tempfile.TemporaryFile("w+") as out:
        p = subprocess.Popen([os.path.abspath(binary), task, str(rounds), str(port)], stdout=out, cwd=ROOT)
        _, status, used = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        text = out.read().strip()
    if p.returncode != 0 or " " not in text:
        sys.exit(f"{binary} {task}: exit {p.returncode}: {text}")
    seconds, checksum = text.split(" ", 1)
    peak = used.ru_maxrss / (1 if platform.system() == "Darwin" else 1 / 1024)
    return float(seconds), used.ru_utime + used.ru_stime, peak / 1048576, checksum


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default="rain")
    ap.add_argument("--also", action="append", default=[], metavar="NAME=BINARY")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--tasks", default=",".join(TASKS))
    ap.add_argument("--save")
    ap.add_argument("--quick", action="store_true")
    o = ap.parse_args()
    runs = 1 if o.quick else o.runs
    work = tempfile.mkdtemp(prefix="rs")
    server = None
    try:
        go = langs.env_for("go")
        subprocess.run([o.rain, "build", HERE + "/bench.rn", "-o", work + "/rain"], check=True)
        subprocess.run(["go", "build", "-o", work + "/go", HERE + "/go/bench.go", HERE + "/go/numbers.go",
                        HERE + "/go/secrets.go", HERE + "/go/system.go"], check=True, env=go)
        subprocess.run(["go", "build", "-o", work + "/server", HERE + "/server/server.go"], check=True, env=go)
        programs = {"rain": work + "/rain"}
        older = dict(d.split("=", 1) for d in o.also)
        programs.update(older)
        programs["go"] = work + "/go"
        server = subprocess.Popen([work + "/server"], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        port = int(server.stdout.readline())
        results = {}
        load = [os.getloadavg()[0]]
        for task in o.tasks.split(","):
            rounds = max(1, TASKS[task] // 100) if o.quick else TASKS[task]
            got = {name: [] for name in programs if not (name == "go" and task in NOT_GO)}
            for _ in range(runs):
                for name in got:
                    got[name].append(once(programs[name], task, rounds, port))
            # An older Rain (--also) may differ where a fault was fixed since.
            sums = {n: {r[3] for r in rs} for n, rs in got.items()}
            if any(sums[n] != sums["rain"] or len(sums[n]) != 1 for n in sums if n not in older):
                sys.exit(f"{task}: checksums differ: {sums}")
            for n in older:
                if n in sums and sums[n] != sums["rain"]:
                    print(f"{task}: {n} has another result: {sums[n]}, not {sums['rain']}")
            results[task] = {
                name: {"seconds": statistics.median(r[0] for r in rs),
                       "fastest": min(r[0] for r in rs),
                       "slowest": max(r[0] for r in rs),
                       "cpu": statistics.median(r[1] for r in rs),
                       "peak_mb": max(r[2] for r in rs)} for name, rs in got.items()}
            line = "  ".join(f"{n} {r['seconds']:.3f}s ({r['peak_mb']:.0f} MB)" for n, r in results[task].items())
            ratio = f"  rain/go {results[task]['rain']['seconds'] / results[task]['go']['seconds']:.2f}" if "go" in got else ""
            print(f"{task:16} {line}{ratio}", flush=True)
        load.append(os.getloadavg()[0])
        if o.save:
            say = lambda c: subprocess.run(c, capture_output=True, text=True).stdout.strip().split("\n")[0]
            with open(o.save, "w") as f:
                json.dump({"date": datetime.date.today().isoformat(), "machine": platform.platform(),
                           "rain": say([o.rain, "--version"]), "go": say(["go", "version"]),
                           "runs": runs, "load": load, "rounds": {t: TASKS[t] for t in results},
                           "results": results}, f, indent=1)
                f.write("\n")
    finally:
        if server:
            server.stdin.close()
            server.wait(10)
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
