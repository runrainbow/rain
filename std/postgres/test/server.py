"""A PostgreSQL server of our own for tests and benchmarks: its data in a
short temporary folder, on 127.0.0.1 with a free port and a Unix socket in
that folder, small, and deleted when it's done. It never touches Homebrew's
service or its data.
"""

import os
import shutil
import socket
import subprocess
import tempfile
import time

import certificates

BIN = os.environ.get("POSTGRES_HOME", "/opt/homebrew/opt/postgresql@19") + "/bin/"
PASSWORD = "only for tests"

# Who may log in how. The first line that fits is the one that counts.
HBA = """
local   all  open     trust
host    all  open     127.0.0.1/32  trust
local   all  clear    password
host    all  clear    127.0.0.1/32  password
host    all  old      127.0.0.1/32  md5
hostssl all  certain  127.0.0.1/32  cert
hostssl all  secure   127.0.0.1/32  scram-sha-256
local   all  all      scram-sha-256
host    all  all      127.0.0.1/32  scram-sha-256
"""


class Server:
    def __init__(self, tls=True, settings=()):
        self.tls = tls
        self.settings = settings
        self.process = None

    def __enter__(self):
        # A Unix socket's path is at most 103 bytes, so the folder's is short.
        self.folder = tempfile.mkdtemp(prefix="pn", dir="/tmp")
        try:
            self.start()
        except BaseException:
            log = self.folder + "/log"
            print(open(log).read()[-2000:] if os.path.exists(log) else "")
            self.__exit__()
            raise
        return self

    def start(self):
        data = self.folder + "/data"
        secret = self.folder + "/password"
        with open(secret, "w") as f:
            f.write(PASSWORD + "\n")
        subprocess.run([BIN + "initdb", "-D", data, "-U", "postgres", "-A", "scram-sha-256", "--pwfile", secret,
                        "-E", "UTF8", "--locale=C", "--no-sync"], check=True, capture_output=True)
        with open(data + "/pg_hba.conf", "w") as f:
            f.write(HBA)
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            self.port = s.getsockname()[1]
        settings = {"listen_addresses": "127.0.0.1", "port": self.port, "unix_socket_directories": self.folder,
                    "shared_buffers": "32MB", "max_connections": 20, "fsync": "off", "autovacuum": "off",
                    "max_parallel_workers": 0, "md5_password_warnings": "off"}
        if self.tls:
            certificates.make(self.folder + "/tls")
            tls = self.folder + "/tls/"
            settings |= {"ssl": "on", "ssl_cert_file": tls + "server.pem", "ssl_key_file": tls + "server.key",
                         "ssl_ca_file": tls + "ca.pem"}
        settings |= dict(self.settings)
        # In the file, not on the command line, where `alter system` couldn't
        # change them.
        with open(data + "/postgresql.conf", "a") as f:
            f.writelines(f"{k} = '{v}'\n" for k, v in settings.items())
        with open(self.folder + "/log", "w") as log:
            self.process = subprocess.Popen(
                [BIN + "postgres", "-D", data],
                stdout=log, stderr=log, env=dict(os.environ, LC_ALL="C"))
        for _ in range(240):
            if subprocess.run([BIN + "pg_isready", "-q", "-h", self.folder, "-p", str(self.port)]).returncode == 0:
                return
            if self.process.poll() is not None:
                break
            time.sleep(0.25)
        raise RuntimeError("the server didn't start")

    def psql(self, sql, database="postgres"):
        env = dict(os.environ, PGPASSWORD=PASSWORD)
        r = subprocess.run([BIN + "psql", "-X", "-q", "-v", "ON_ERROR_STOP=1", "-h", self.folder, "-p", str(self.port),
                            "-U", "postgres", "-d", database, "-At"], input=sql, text=True, capture_output=True, env=env)
        if r.returncode != 0:
            raise RuntimeError(r.stderr)
        return r.stdout

    def __exit__(self, *_):
        if self.process and self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(30)
            except subprocess.TimeoutExpired:
                self.process.kill()
                self.process.wait()
        shutil.rmtree(self.folder, ignore_errors=True)
