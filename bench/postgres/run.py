#!/usr/bin/env python3
"""Times the PostgreSQL driver, with PostgreSQL's own programs beside it
where they do the same work.

    python3 bench/postgres/run.py                # build, 3 runs each, print
    python3 bench/postgres/run.py --tasks scan   # some of them
    python3 bench/postgres/run.py --save X.json  # keep the results

It starts a server of its own (std/postgres/test/server.py), whose shared_buffers are
128 MB here so that the table is in memory. The programs take turns, so a
busy moment hits them all. Seconds are wall time inside the program;
processor time and peak memory are the client's alone.

Beside it: `pgbench` for logging in, selects by key and inserts, all over
the same Unix socket with the same statements; `psql -At -o /dev/null` for
reading many rows, which also makes each a line of text, but holds the
whole result in memory. For the rest there's nothing that does the same.
"""

import argparse
import datetime
import json
import os
import platform
import re
import shutil
import statistics
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, ROOT + "/std/postgres/test")
sys.dont_write_bytecode = True
import server  # noqa: E402

# What each does this many times (`scan` and `discard` read 200,000 rows).
TASKS = {"connect": 300, "connect_tls": 300, "ping": 30_000, "point": 30_000, "query": 30_000, "scan": 5, "discard": 5,
         "insert": 30_000}
SETUP = """
create role bench login superuser password 'bench';
create table people (id bigint primary key, name varchar(80) not null, score float8 not null,
  made timestamp not null, note varchar(400));
insert into people select i, 'person number ' || i, i / 4.0, timestamp '2026-01-01' + i * interval '1 second',
  case when i % 5 = 0 then null else repeat('note ', 1 + i % 16) end from generate_series(1, 200000) i;
create table scratch (id bigserial primary key, name varchar(80) not null, score float8 not null, note varchar(400));
vacuum analyze people;
"""
POINT = "\\set id random(1, 200000)\nselect id, name, score from people where id = :id;\n"
INSERT = "begin;\n" + "insert into scratch (name, score, note) values (:name, :score, null);\n" * 30 + "commit;\n"


def measured(command, env=None, stdin=None):
    with tempfile.TemporaryFile("w+") as out:
        p = subprocess.Popen(command, stdout=out, stderr=subprocess.STDOUT, env=env)
        _, status, used = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        text = out.read().strip()
    if p.returncode != 0:
        sys.exit(f"{command}: exit {p.returncode}: {text}")
    peak = used.ru_maxrss / (1 if platform.system() == "Darwin" else 1 / 1024)
    return text, used.ru_utime + used.ru_stime, peak / 1048576


def rain(binary, s, task, rounds):
    command = [binary, task.split("+")[0], s.folder, str(s.port), str(rounds)]
    if task == "connect_tls":
        command.append(s.folder + "/tls/ca.pem")
    text, cpu, peak = measured(command)
    if "error" in text:
        sys.exit(f"{task}: {text}")
    seconds, checksum = text.split(" ", 1)
    return float(seconds), cpu, peak, checksum


def beside(s, work, task, rounds):
    """PostgreSQL's own program doing the same; None when there's none."""
    env = dict(os.environ, PGPASSWORD="bench")
    where = ["-h", s.folder, "-p", str(s.port), "-U", "bench"]
    if task == "scan":
        sql = "select id, name, score, made, note from people;"
        text, cpu, peak = measured([server.BIN + "psql", "-X", "-At", "-o", "/dev/null", "-c", "\\timing on"]
                                   + [x for _ in range(rounds) for x in ("-c", sql)] + where + ["-d", "postgres"], env)
        return sum(map(float, re.findall(r"Time: ([\d.]+) ms", text))) / 1000, cpu, peak
    scripts = {"connect": ("select 1;", ["-C", "-t", str(rounds)]),
               "point": (POINT, ["-M", "prepared", "-t", str(rounds)]),
               "query": (POINT, ["-M", "extended", "-t", str(rounds)]),
               "insert": (INSERT, ["-M", "prepared", "-D", "name=person", "-D", "score=1.5", "-t", str(rounds // 30)])}
    if task not in scripts:
        return None
    script, more = scripts[task]
    with open(work + "/script.sql", "w") as f:
        f.write(script)
    text, cpu, peak = measured([server.BIN + "pgbench", "-n", "-f", work + "/script.sql"] + more + where + ["postgres"], env)
    if task == "connect":
        each = float(re.search(r"average connection time = ([\d.]+) ms", text)[1])
        return each * rounds / 1000, cpu, peak
    each = float(re.search(r"latency average = ([\d.]+) ms", text)[1])
    return each * (rounds // 30 if task == "insert" else rounds) / 1000, cpu, peak


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default="rain")
    ap.add_argument("--runs", type=int, default=3)
    ap.add_argument("--tasks", default=",".join(TASKS))
    ap.add_argument("--save")
    o = ap.parse_args()
    work = tempfile.mkdtemp(prefix="rb")
    try:
        rain_command = os.path.abspath(o.rain) if "/" in o.rain else o.rain
        subprocess.run([rain_command, "build", HERE + "/bench.rn", "-o", work + "/rain"], check=True)
        results = {}
        with server.Server(settings={"shared_buffers": "128MB"}.items()) as s:
            s.psql(SETUP)
            for task in o.tasks.split(","):
                rounds = TASKS[task]
                got = {"rain": [], "postgres": []}
                for _ in range(o.runs):
                    got["rain"].append(rain(work + "/rain", s, task, rounds))
                    other = beside(s, work, task, rounds)
                    if other:
                        got["postgres"].append(other)
                if len({r[3] for r in got["rain"]}) != 1:
                    sys.exit(f"{task}: the runs read different things")
                results[task] = {n: {"seconds": statistics.median(r[0] for r in rs), "fastest": min(r[0] for r in rs),
                                     "cpu": statistics.median(r[1] for r in rs), "peak_mb": max(r[2] for r in rs)}
                                 for n, rs in got.items() if rs}
                print(f"{task:12} " + "   ".join(f"{n} {r['seconds']:.3f}s (cpu {r['cpu']:.3f}, {r['peak_mb']:.0f} MB)"
                                                 for n, r in results[task].items()), flush=True)
        if o.save:
            with open(o.save, "w") as f:
                json.dump({"date": datetime.date.today().isoformat(), "machine": platform.platform(),
                           "load": os.getloadavg()[0], "runs": o.runs, "rounds": TASKS, "results": results}, f, indent=1)
                f.write("\n")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
