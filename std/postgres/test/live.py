#!/usr/bin/env python3
"""Runs the driver's tests, those against a real PostgreSQL server included.

    python3 std/postgres/test/live.py [--rain PATH] [--filter TEXT] [--release] [TEST_FILE...]

It starts a server of its own (test/server.py), with its data in a
temporary folder, and stops and deletes it afterwards. The tests run one at
a time, since they change the server's accounts and settings.
"""

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
import urllib.parse

HERE = os.path.dirname(os.path.abspath(__file__))
STD = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True
import server  # noqa: E402


def private_tests(rain, options):
    """The tests of what's private to the drop (tests/fixtures/postgres/private),
    which a program can't reach: each is added to a copy of its source file."""
    fixtures = os.path.dirname(STD) + "/tests/fixtures/postgres"
    with tempfile.TemporaryDirectory(prefix="pp") as work:
        # A copy, since a test sees no files outside its own folder.
        os.makedirs(work + "/tests/fixtures/postgres")
        shutil.copy(fixtures + "/saslprep.txt", work + "/tests/fixtures/postgres/")
        shutil.copytree(os.path.dirname(HERE), work + "/src", ignore=lambda _, names: [n for n in names if not n.endswith(".rn")])
        os.rename(work + "/src/postgres.rn", work + "/src/postgres_private.rn")
        for f in os.listdir(work + "/src"):
            # The examples name the real drop; `rain test --std-docs` runs them.
            with open(f"{work}/src/{f}", "r+") as source:
                text = source.read().replace("```rain", "```text")
                source.seek(0)
                source.write(text)
        for f in os.listdir(fixtures + "/private"):
            with open(f"{work}/src/{f}", "a") as out, open(f"{fixtures}/private/{f}") as extra:
                out.write("\n" + extra.read())
        with open(work + "/rain.yml", "w") as f:
            f.write('name: postgres_private\nedition: "2026"\ncapabilities: [net, fs.read]\n')
        return subprocess.run([rain, "test", *options], cwd=work).returncode


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default="rain")
    ap.add_argument("--filter")
    ap.add_argument("--release", action="store_true")
    ap.add_argument("--limit", type=int, default=240, help="seconds a test file may take")
    ap.add_argument("files", nargs="*")
    o = ap.parse_args()
    tests = [os.path.abspath(f) for f in o.files] or sorted(
        HERE + "/" + f for f in os.listdir(HERE) if f.endswith("_test.rn"))
    rain = os.path.abspath(o.rain) if "/" in o.rain else o.rain
    more = (["--filter", o.filter] if o.filter else []) + (["--release"] if o.release else [])
    with server.Server() as s:
        tls = s.folder + "/tls/"
        password = urllib.parse.quote(server.PASSWORD)
        ca = urllib.parse.quote(tls + "ca.pem", safe="")
        # OpenSSL takes SSL_CERT_FILE for the system's authorities, so one
        # test can see them trusted when no ssl_ca is given.
        env = dict(os.environ, SSL_CERT_FILE=tls + "ca.pem",
                   RAIN_POSTGRES_TEST_URL=f"postgres://postgres:{password}@127.0.0.1:{s.port}/postgres"
                                          f"?sslmode=verify-full&sslrootcert={ca}")
        command = [rain, "test", "--jobs", "1", *more]
        worst = 0 if o.files else private_tests(rain, more)
        for t in tests:
            try:
                worst = max(worst, subprocess.run(command + [t], cwd=STD, env=env,
                                                  timeout=o.limit).returncode)
            except subprocess.TimeoutExpired:
                print(f"{t}: took more than {o.limit} s")
                worst = 1
        return worst


if __name__ == "__main__":
    sys.exit(main())
