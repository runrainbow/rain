#!/usr/bin/env python3
"""Times Rain's MySQL driver against MySQL's own C client (libmysqlclient).

    python3 bench/mysql/run.py                      # build, 5 runs each, print
    python3 bench/mysql/run.py --rain PATH          # with another compiler
    python3 bench/mysql/run.py --driver NAME=BINARY # also a built bench program
    python3 bench/mysql/run.py --save FILE.json     # keep the results
    python3 bench/mysql/run.py --quick              # one short run, to test this

It starts its own MySQL server on a Unix socket, with a new data folder in
a temporary folder, and stops and deletes it afterwards. It never touches
Homebrew's service or its data. The programs take turns on each task, so
a busy moment hits them all, and each must print the same checksum.
Seconds are wall time inside the program; processor time and peak memory
are the client's alone (the server is another process).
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
import time

HERE = os.path.dirname(os.path.abspath(__file__))
MYSQL = os.environ.get("MYSQL_HOME", "/opt/homebrew/opt/mysql")
# Rounds, and rounds with --quick.
TASKS = {
    "connect": (300, 10),
    "ping": (30_000, 300),
    "point": (30_000, 300),
    "text": (5, 1),
    "binary": (5, 1),
    "insert": (30_000, 300),
    "blob": (5, 1),
}
SETUP = """
create database bench;
create user bench@localhost identified by 'bench';
grant all on *.* to bench@localhost;
use bench;
set session cte_max_recursion_depth = 1000000;
create table people (id bigint primary key auto_increment, name varchar(80) not null,
  score double not null, made datetime not null, note varchar(400));
insert into people (name, score, made, note)
  with recursive n(i) as (select 1 union all select i + 1 from n where i < 200000)
  select concat('person number ', i), i / 4, '2026-01-01' + interval i second,
    if(i % 5 = 0, null, repeat('note ', 1 + i % 16)) from n;
create table scratch (id bigint primary key auto_increment, name varchar(80) not null,
  score double not null, note varchar(400));
"""


class Server:
    def __enter__(self):
        self.dir = tempfile.mkdtemp(prefix="rm")
        self.socket = self.dir + "/s"
        base = [MYSQL + "/bin/mysqld", "--no-defaults", "--datadir=" + self.dir + "/data",
                "--log-error=" + self.dir + "/log"]
        self.process = None
        try:
            subprocess.run(base + ["--initialize-insecure"], check=True)
            self.process = subprocess.Popen(
                base + ["--socket=" + self.socket, "--skip-networking", "--mysqlx=OFF",
                        "--skip-log-bin", "--innodb-buffer-pool-size=256M",
                        "--max-allowed-packet=128M"],
                stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            client = [MYSQL + "/bin/mysql", "--no-defaults", "-uroot", "--socket=" + self.socket]
            for _ in range(240):
                if subprocess.run(client + ["-e", "select 1"], capture_output=True).returncode == 0:
                    break
                if self.process.poll() is not None:
                    break
                time.sleep(0.25)
            subprocess.run(client, input=SETUP, text=True, check=True)
        except BaseException:
            print(open(self.dir + "/log").read()[-2000:] if os.path.exists(self.dir + "/log") else "")
            self.__exit__()
            raise
        return self

    def __exit__(self, *_):
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(60)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        shutil.rmtree(self.dir, ignore_errors=True)


def once(binary, task, socket, rounds):
    with tempfile.TemporaryFile("w+") as out:
        p = subprocess.Popen([binary, task, socket, str(rounds)], stdout=out)
        _, status, used = os.wait4(p.pid, 0)
        p.returncode = os.waitstatus_to_exitcode(status)
        out.seek(0)
        text = out.read().strip()
    if p.returncode != 0 or " " not in text or "error" in text:
        sys.exit(f"{binary} {task}: exit {p.returncode}: {text}")
    seconds, checksum = text.split(" ", 1)
    peak = used.ru_maxrss / (1 if platform.system() == "Darwin" else 1 / 1024)
    return float(seconds), used.ru_utime + used.ru_stime, peak / 1048576, checksum


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default="rain")
    ap.add_argument("--driver", action="append", default=[], metavar="NAME=BINARY")
    ap.add_argument("--runs", type=int, default=5)
    ap.add_argument("--tasks", default=",".join(TASKS))
    ap.add_argument("--save")
    ap.add_argument("--quick", action="store_true")
    o = ap.parse_args()
    runs = 1 if o.quick else o.runs
    work = tempfile.mkdtemp(prefix="rb")
    try:
        subprocess.run([o.rain, "build", HERE + "/bench.rn", "-o", work + "/rain"], check=True)
        subprocess.run(["cc", "-O2", HERE + "/bench.c", f"-I{MYSQL}/include/mysql",
                        f"-L{MYSQL}/lib", f"-Wl,-rpath,{MYSQL}/lib", "-lmysqlclient",
                        "-o", work + "/c"], check=True)
        programs = {"rain": work + "/rain"}
        programs.update(d.split("=", 1) for d in o.driver)
        programs["c"] = work + "/c"
        results = {}
        load = [os.getloadavg()[0]]
        with Server() as server:
            for task in o.tasks.split(","):
                rounds = TASKS[task][1 if o.quick else 0]
                got = {name: [] for name in programs}
                for _ in range(runs):
                    for name, binary in programs.items():
                        got[name].append(once(binary, task, server.socket, rounds))
                if len({r[3] for rs in got.values() for r in rs}) != 1:
                    sys.exit(f"{task}: checksums differ: { {n: rs[0][3] for n, rs in got.items()} }")
                results[task] = {
                    name: {"seconds": statistics.median(r[0] for r in rs),
                           "fastest": min(r[0] for r in rs),
                           "cpu": statistics.median(r[1] for r in rs),
                           "peak_mb": max(r[2] for r in rs)} for name, rs in got.items()}
                line = "  ".join(f"{n} {r['seconds']:.3f}s (cpu {r['cpu']:.3f}, {r['peak_mb']:.0f} MB)"
                                 for n, r in results[task].items())
                print(f"{task:8} {line}", flush=True)
        load.append(os.getloadavg()[0])
        if o.save:
            with open(o.save, "w") as f:
                json.dump({"date": datetime.date.today().isoformat(), "machine": platform.platform(),
                           "mysql": subprocess.run([MYSQL + "/bin/mysqld", "--version"],
                                                   capture_output=True, text=True).stdout.strip(),
                           "rain": subprocess.run([o.rain, "--version"], capture_output=True,
                                                  text=True).stdout.strip(),
                           "runs": runs, "load": load, "rounds": {t: TASKS[t][0] for t in results},
                           "results": results}, f, indent=1)
                f.write("\n")
    finally:
        shutil.rmtree(work, ignore_errors=True)


if __name__ == "__main__":
    main()
