#!/usr/bin/env python3
"""HTTP load test (M9): builds bench/http/server.rn natively and runs it
with the leak check on, then drives it with ApacheBench (`ab`, part of
macOS): first with keep-alive, then with a new connection per request. It
samples the server's memory as it goes. The server stops once it has
answered every request, and must exit 0: with RAIN_CHECK_LEAKS=1, a native
binary exits 1 if any allocation wasn't freed.

    bench/load.py [--keepalive N] [--connections N] [--concurrency C]
"""
import argparse, os, re, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
RAIN = os.path.join(ROOT, "target", "debug", "rain")
OUT = os.path.join(HERE, "out")
URL = "http://127.0.0.1:8099/"


def rss_kb(pid):
    out = subprocess.run(["ps", "-o", "rss=", "-p", str(pid)], capture_output=True, text=True)
    return int(out.stdout.strip() or 0)


def ab(args):
    """Requests per second, and failures other than a different length
    (the body says how many hits there were, so its length grows)."""
    out = subprocess.run(["ab", "-q"] + args + [URL], capture_output=True, text=True)
    rate = re.search(r"Requests per second:\s+([\d.]+)", out.stdout)
    kinds = re.search(r"\(Connect: (\d+), Receive: (\d+), Length: \d+, Exceptions: (\d+)\)", out.stdout)
    non2xx = re.search(r"Non-2xx responses:\s+(\d+)", out.stdout)
    if out.returncode != 0 or not rate:
        sys.exit(f"ab failed:\n{out.stdout}\n{out.stderr}")
    failed = sum(int(k) for k in kinds.groups()) if kinds else 0
    failed += int(non2xx.group(1)) if non2xx else 0
    return float(rate.group(1)), failed


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--keepalive", type=int, default=100_000, help="requests over keep-alive connections")
    ap.add_argument("--connections", type=int, default=20_000, help="requests with a new connection each")
    ap.add_argument("--concurrency", type=int, default=50)
    a = ap.parse_args()
    total = a.keepalive + a.connections
    src = open(os.path.join(HERE, "http", "server.rn")).read()
    if f"LIMIT = {total:_}" not in src:
        sys.exit(f"bench/http/server.rn's LIMIT must be {total:_} for these counts")
    os.makedirs(OUT, exist_ok=True)
    binary = os.path.join(OUT, "http-server")
    subprocess.run([RAIN, "build", os.path.join(HERE, "http", "server.rn"), "-o", binary],
                   check=True, capture_output=True)
    env = dict(os.environ, RAIN_CHECK_LEAKS="1")
    server = subprocess.Popen([binary], stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                              text=True, env=env)
    assert server.stdout.readline().strip() == "listening"
    start = rss_kb(server.pid)
    rate1, failed1 = ab(["-k", "-n", str(a.keepalive), "-c", str(a.concurrency)])
    mid = rss_kb(server.pid)
    rate2, failed2 = ab(["-n", str(a.connections), "-c", str(min(a.concurrency, 20))])
    end = rss_kb(server.pid)
    out, err = server.communicate(timeout=30)
    print(f"keep-alive:     {a.keepalive} requests, {rate1:,.0f}/s, {failed1} failed")
    print(f"new connection: {a.connections} requests, {rate2:,.0f}/s, {failed2} failed")
    print(f"server memory:  {start} KB at start, {mid} KB after keep-alive, {end} KB at the end")
    print(f"server:         {out.strip()!r}, exit {server.returncode}"
          + (f", stderr {err.strip()!r}" if err.strip() else ""))
    if server.returncode != 0 or failed1 or failed2:
        sys.exit(1)
    print("no leaks")


if __name__ == "__main__":
    main()
