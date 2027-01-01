#!/usr/bin/env python3
"""Records what a real server says in a whole session, for the fuzz test to
damage: tests/fixtures/postgres/session.hex, and login.hex for a login with
SCRAM.

    python3 std/postgres/test/record.py [PATH OF RAIN]

The client is the drop's own (test/session.rn), through a Unix socket that
passes everything on. A line is what the server said between two things the
client said.
"""

import os
import select
import socket
import subprocess
import sys
import threading

HERE = os.path.dirname(os.path.abspath(__file__))
STD = os.path.dirname(os.path.dirname(HERE))
sys.path.insert(0, HERE)
sys.dont_write_bytecode = True
import server  # noqa: E402


def relay(listener, target, sessions):
    while True:
        try:
            client, _ = listener.accept()
        except OSError:
            return
        real = socket.socket(socket.AF_UNIX)
        real.connect(target)
        said = []
        asked = True
        while True:
            for s in select.select([client, real], [], [])[0]:
                data = s.recv(1 << 20)
                if s is client:
                    if data:
                        real.sendall(data)
                        asked = True
                    else:
                        real.close()
                        client.close()
                        sessions.append(said)
                        break
                elif data:
                    client.sendall(data)
                    if asked:
                        said.append(b"")
                        asked = False
                    said[-1] += data
            else:
                continue
            break


with server.Server(tls=False) as s:
    s.psql("create role open login; create role recorded login password 'secret'; grant all on database postgres to open;")
    folder = s.folder + "/r"
    os.mkdir(folder)
    listener = socket.socket(socket.AF_UNIX)
    listener.bind(f"{folder}/.s.PGSQL.5432")
    listener.listen(5)
    sessions = []
    threading.Thread(target=relay, args=(listener, f"{s.folder}/.s.PGSQL.{s.port}", sessions), daemon=True).start()
    env = dict(os.environ, RAIN_POSTGRES_RECORD=folder)
    rain = sys.argv[1] if len(sys.argv) > 1 else "rain"
    rain = os.path.abspath(rain) if "/" in rain else rain
    subprocess.run([rain, "test", "--jobs", "1", "--filter", "through a recorder",
                    HERE + "/fuzz_test.rn"], cwd=STD, env=env, check=True, timeout=240)
    for name, said in zip(("session", "login"), sessions):
        with open(f"{STD}/../tests/fixtures/postgres/{name}.hex", "w") as f:
            f.writelines(part.hex() + "\n" for part in said)
        print(name, len(said), "parts,", sum(map(len, said)), "bytes")
