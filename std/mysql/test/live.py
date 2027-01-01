#!/usr/bin/env python3
"""Runs the mysql drop's tests, those against a real MySQL server included.

    python3 std/mysql/test/live.py [--rain PATH] [--filter TEXT] [--release]

It starts a server of its own, with its data in a temporary folder and TCP
on 127.0.0.1 with a free port, and stops and deletes it afterwards. It
never touches Homebrew's service or its data. The tests run one at a time,
since they change the server's settings.
"""

import argparse
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
STD = os.path.dirname(os.path.dirname(HERE))
MYSQL = os.environ.get("MYSQL_HOME", "/opt/homebrew/opt/mysql")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--rain", default="rain")
    ap.add_argument("--filter")
    ap.add_argument("--release", action="store_true")
    o = ap.parse_args()
    # A Unix socket's path is at most 103 bytes, so the folder's is short.
    folder = tempfile.mkdtemp(prefix="mn", dir="/tmp")
    fixtures = os.path.dirname(STD) + "/tests/fixtures/mysql/"
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    base = [MYSQL + "/bin/mysqld", "--no-defaults", "--datadir=" + folder + "/data",
            "--log-error=" + folder + "/log"]
    server = None
    try:
        subprocess.run(base + ["--initialize-insecure"], check=True)
        server = subprocess.Popen(
            base + ["--socket=" + folder + "/s", "--bind-address=127.0.0.1", f"--port={port}",
                    "--ssl-ca=" + fixtures + "ca.pem", "--ssl-cert=" + fixtures + "server.pem",
                    "--ssl-key=" + fixtures + "server.key", "--mysqlx=OFF", "--skip-log-bin",
                    "--max-allowed-packet=128M"],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        ping = [MYSQL + "/bin/mysqladmin", "--no-defaults", "-uroot", "--socket=" + folder + "/s", "ping"]
        for _ in range(240):
            if subprocess.run(ping, capture_output=True).returncode == 0:
                break
            if server.poll() is not None:
                sys.exit(open(folder + "/log").read()[-2000:])
            time.sleep(0.25)
        # OpenSSL takes SSL_CERT_FILE for the system's authorities, which
        # one test needs to be some it knows.
        env = dict(os.environ, SSL_CERT_FILE=fixtures + "ca.pem",
                   RAIN_MYSQL_TEST_URL=f"mysql://root@127.0.0.1:{port}/?ssl-mode=required")
        rain = os.path.abspath(o.rain) if "/" in o.rain else o.rain
        tests = sorted(HERE + "/" + f for f in os.listdir(HERE) if f.endswith("_test.rn"))
        command = [rain, "test", "--jobs", "1"]
        command += ["--filter", o.filter] if o.filter else []
        command += ["--release"] if o.release else []
        return max(subprocess.run(command + [t], cwd=STD, env=env).returncode for t in tests)
    finally:
        if server and server.poll() is None:
            server.terminate()
            try:
                server.wait(60)
            except subprocess.TimeoutExpired:
                server.kill()
                server.wait()
        shutil.rmtree(folder, ignore_errors=True)


if __name__ == "__main__":
    sys.exit(main())
