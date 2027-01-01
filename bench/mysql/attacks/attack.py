#!/usr/bin/env python3
"""Attacks a Rain MySQL driver as a hostile server or someone in between.

    python3 attack.py PROBE_BINARY [-v] [-k TEXT]

Each case is a small fake server and what the client must do. They follow
real vulnerabilities in MySQL servers' clients and drivers (named in each
case). A case fails when the client panics, hangs, uses much memory,
gives away the password, sends what it must not, or accepts what it
should refuse. Needs `openssl` for the certificates.
"""

import argparse
import concurrent.futures
import hashlib
import os
import re
import socket
import ssl
import struct
import subprocess
import sys
import tempfile
import threading
import time

SECRET = b"hunter2-Tr0ub4dor"
NONCE = b"abcdefghijklmnopqrst"
SSL, LOCAL_FILES, PLUGIN_AUTH, DEPRECATE_EOF = 0x800, 0x80, 0x80000, 0x1000000
CAPS = 0x1 | 0x4 | 0x8 | 0x200 | 0x2000 | 0x8000 | 0x20000 | PLUGIN_AUTH | 0x200000 | DEPRECATE_EOF
MIB = 1 << 20


def lenenc(n):
    if n < 251:
        return bytes([n])
    if n < 1 << 16:
        return b"\xfc" + struct.pack("<H", n)
    if n < 1 << 24:
        return b"\xfd" + struct.pack("<I", n)[:3]
    return b"\xfe" + struct.pack("<Q", n)


def text(b):
    return lenenc(len(b)) + b


class Peer:
    """The server's side of one connection, remembering all it was sent."""

    def __init__(self, sock):
        self.sock, self.seq, self.got, self.packets = sock, 0, b"", []
        sock.settimeout(8)

    def exactly(self, n):
        out = b""
        while len(out) < n:
            piece = self.sock.recv(min(n - len(out), MIB))
            if not piece:
                raise EOFError
            out += piece
        if len(self.got) < 4 * MIB:
            self.got += out
        return out

    def read(self):
        """The client's next message, its pieces joined."""
        whole = []
        while True:
            head = self.exactly(4)
            size = int.from_bytes(head[:3], "little")
            self.seq = (head[3] + 1) & 255
            whole.append(self.exactly(size))
            if size < 0xFFFFFF:
                break
        message = b"".join(whole)
        self.packets.append(message)
        return message

    def raw(self, data):
        self.sock.sendall(data)

    def send(self, payload, seq=None):
        if seq is not None:
            self.seq = seq
        out = b""
        while True:
            piece, payload = payload[:0xFFFFFF], payload[0xFFFFFF:]
            out += struct.pack("<I", len(piece))[:3] + bytes([self.seq]) + piece
            self.seq = (self.seq + 1) & 255
            if len(piece) < 0xFFFFFF:
                break
        self.raw(out)

    def drain(self, seconds=1.0):
        """Whatever else the client says before it goes or falls silent."""
        self.sock.settimeout(seconds)
        try:
            while True:
                piece = self.sock.recv(65536)
                if not piece:
                    return
                self.got += piece
        except OSError:
            pass

    def tls(self, cert):
        ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ctx.load_cert_chain(cert + ".pem", cert + ".key")
        self.sock = ctx.wrap_socket(self.sock, server_side=True)

    def greet(self, plugin=b"mysql_native_password", caps=CAPS, version=b"8.0.36-fake", nonce=NONCE):
        self.send(greeting(plugin, caps, version, nonce), 0)

    def login(self, **kw):
        self.greet(**kw)
        self.read()
        self.send(ok())

    def rows(self, rows, code=253, count=None, columns=1):
        """A text result: its columns, `rows` (whole payloads), the end."""
        self.send(lenenc(count if count is not None else columns))
        for _ in range(columns):
            self.send(column(code))
        for r in rows:
            self.send(r)
        self.send(end())

    def statement(self, params=1, columns=1, code=253):
        self.read()
        self.send(b"\0" + struct.pack("<IHHBH", 1, columns, params, 0, 0))
        for _ in range(params + columns):
            self.send(column(code))


def greeting(plugin=b"mysql_native_password", caps=CAPS, version=b"8.0.36-fake", nonce=NONCE):
    return (b"\x0a" + version + b"\0" + struct.pack("<I", 7) + nonce[:8] + b"\0" + struct.pack("<H", caps & 0xFFFF)
            + b"\xff" + struct.pack("<H", 2) + struct.pack("<H", caps >> 16) + bytes([len(nonce) + 1]) + bytes(10)
            + nonce[8:] + b"\0" + plugin + b"\0")


def ok(first=b"\0"):
    return first + b"\0\0" + struct.pack("<HH", 2, 0)


def end():
    return ok(b"\xfe")


def err(message=b"no"):
    return b"\xff" + struct.pack("<H", 1105) + b"#HY000" + message


def column(code=253, name=b"c", length=255):
    return (text(b"def") + text(b"d") + text(b"t") + text(b"t") + text(name) + text(name) + b"\x0c"
            + struct.pack("<HIBHBH", 45, length, code, 0, 0, 0))


CASES = []


def case(name, why, action="query", mode="disabled", want="error", host="127.0.0.1", ca=False, memory=60,
         check=None, seconds=7):
    def add(f):
        CASES.append(dict(name=name, why=why, action=action, mode=mode, want=want, host=host, ca=ca, memory=memory,
                          serve=f, check=check, seconds=seconds))
        return f
    return add


def nothing_sent(p, line):
    return f"the client sent {len(p.got)} bytes before giving up" if p.got else None


# --- a positive control, so a client that refuses everything can't pass

@case("control: a normal query", "", want="ok 1 rows 3 bytes")
def _(p):
    p.login()
    p.read()
    p.rows([text(b"abc")])


@case("control: a trusted certificate", "", mode="verify-identity", host="localhost", ca=True, want="ok 1 rows 3 bytes")
def _(p):
    p.greet(caps=CAPS | SSL)
    p.read()
    p.tls("good")
    p.read()
    p.send(ok())
    p.read()
    p.rows([text(b"abc")])


# --- TLS

for m in ("required", "verify-ca", "verify-identity"):
    @case(f"TLS stripped, {m}", "CVE-2015-3152 (BACKRONYM), CVE-2017-3305 (Riddle)", mode=m, check=nothing_sent)
    def _(p):
        p.greet()
        p.read()
        p.send(ok())
        p.drain()


@case("plaintext slipped in before TLS", "STARTTLS injection, as CVE-2011-0411", mode="required")
def _(p):
    first = greeting(caps=CAPS | SSL)
    p.raw(struct.pack("<I", len(first))[:3] + b"\0" + first + b"\x07\0\0\x02" + ok())
    p.read()
    p.tls("good")
    p.drain()


for cert, why in (("cn-in-org", "CVE-2016-2047, '/CN=' inside another field"), ("wrong-host", "a certificate for another host"),
                  ("untrusted", "a certificate nobody trusted signed")):
    @case(f"certificate: {cert}", why, mode="verify-identity", host="localhost", ca=True)
    def _(p, cert=cert):
        p.greet(caps=CAPS | SSL)
        p.read()
        p.tls(cert)
        p.read()
        p.send(ok())
        p.read()
        p.rows([text(b"abc")])


# --- passwords

for plugin in (b"mysql_clear_password", b"dialog"):
    for tls in (False, True):
        for switch in (False, True):
            @case(f"{plugin.decode()}, {'a switch' if switch else 'first'}, {'an impostor over TLS' if tls else 'no TLS'}",
                  "CVE-2026-55856, CVE-2026-55857, GHSA-3f6p-5ww8-9rcr", mode="required" if tls else "disabled")
            def _(p, plugin=plugin, tls=tls, switch=switch):
                p.greet(plugin=b"caching_sha2_password" if switch else plugin, caps=CAPS | (SSL if tls else 0))
                if tls:
                    p.read()
                    p.tls("untrusted")
                p.read()
                if switch:
                    p.send(b"\xfe" + plugin + b"\0" + NONCE + b"\0")
                    p.read()
                p.send(ok())
                p.drain()


@case("the pre-4.1 password switch", "mysql_old_password, broken since 2004")
def _(p):
    p.greet()
    p.read()
    p.send(b"\xfe")
    p.read()
    p.send(ok())
    p.drain()


def no_key_use(p, line):
    return "the client encrypted the password with the server's key" if any(len(x) == 256 for x in p.packets) else None


def rsa_pem():
    return open("rogue.pub", "rb").read()


@case("full login asked for without TLS", "the password must wait for TLS or a known key")
def _(p):
    p.greet(plugin=b"caching_sha2_password")
    p.read()
    p.send(b"\x01\x04")
    p.read()
    p.drain()


@case("a key nobody asked for", "CVE-2026-114952, an impostor's RSA key", check=no_key_use)
def _(p):
    p.greet(plugin=b"caching_sha2_password")
    p.read()
    p.send(b"\x01\x04")
    p.send(b"\x01" + rsa_pem())
    p.read()
    p.drain()


@case("sha256_password's key, unasked", "CVE-2026-114952", check=no_key_use)
def _(p):
    p.greet(plugin=b"caching_sha2_password")
    p.read()
    p.send(b"\xfesha256_password\0" + NONCE + b"\0")
    p.send(b"\x01" + rsa_pem())
    p.read()
    p.read()
    p.drain()


@case("a key that isn't one", "bad PEM where a key belongs", action="ask-key")
def _(p):
    p.greet(plugin=b"caching_sha2_password")
    p.read()
    p.send(b"\x01\x04")
    p.read()
    p.send(b"\x01-----BEGIN PUBLIC KEY-----\n" + b"A" * 5000)
    p.drain()


@case("switching login method for ever", "a loop the server controls")
def _(p):
    p.greet()
    for i in range(100000):
        p.read()
        p.send(b"\xfemysql_native_password\0" + NONCE + b"\0")


for a in ("nul-user", "nul-database"):
    @case(f"a NUL byte: {a}", "fields that end at NUL, so the rest becomes the next field", action=a, check=nothing_sent)
    def _(p):
        p.greet()
        p.read()
        p.send(ok())
        p.drain()


# --- files

def no_files(p, line):
    if p.packets and struct.unpack("<I", p.packets[0][:4])[0] & LOCAL_FILES:
        return "the client offered to send local files"
    return "the client sent a file" if b"localhost" in p.got or b"root:" in p.got else None


for a in ("query", "infile", "prepared"):
    @case(f"asked for a local file, {a}", "CVE-2021-3779, CVE-2026-61082, CVE-2026-119210, CVE-2026-150089", action=a, check=no_files)
    def _(p, a=a):
        p.login()
        if a == "prepared":
            p.statement()
        p.read()
        p.send(b"\xfb/etc/hosts", 1)
        p.drain()


# --- lengths

for n in (0xFFFFFFFFFFFFFFFF, 1 << 63, (1 << 63) - 1, 0x7FFFFFFF, 1 << 31, 1 << 32):
    @case(f"a value of {n} bytes", "CVE-2026-119279, lengths cut to a smaller number")
    def _(p, n=n):
        p.login()
        p.read()
        # Second, since a row that starts with 0xfe means the end.
        p.rows([text(b"a") + b"\xfe" + struct.pack("<Q", n) + b"abc"], columns=2)

    @case(f"{n} columns", "CVE-2026-101678, memory set aside for a count")
    def _(p, n=n):
        p.login()
        p.read()
        p.send(b"\xfe" + struct.pack("<Q", n), 1)
        p.drain(2)

    @case(f"a column name of {n} bytes", "CVE-2026-151083")
    def _(p, n=n):
        p.login()
        p.read()
        p.send(b"\x01", 1)
        p.send(text(b"def") + text(b"d") + text(b"t") + text(b"t") + b"\xfe" + struct.pack("<Q", n) + b"c")
        p.send(end())


@case("65,535 columns and silence", "memory set aside for a count", memory=60)
def _(p):
    p.login()
    p.read()
    p.send(lenenc(65535), 1)
    p.drain(2)


@case("65,535 parameters and columns for `select ?`", "counts that don't match", action="prepared")
def _(p):
    p.login()
    p.read()
    p.send(b"\0" + struct.pack("<IHHBH", 1, 65535, 65535, 0, 0), 1)
    p.drain(2)


for code, what in ((12, "datetime"), (10, "date"), (11, "time"), (7, "timestamp")):
    for n in (1, 3, 5, 9, 13, 200, 255):
        @case(f"a {what} of {n} bytes", "CVE-2026-101796, reading past a time value", action="prepared")
        def _(p, code=code, n=n):
            p.login()
            p.statement(code=code)
            p.read()
            p.rows([b"\0\0" + bytes([n]) + b"\x01" * min(n, 4)], code=code)

for code in (1, 2, 3, 4, 5, 8, 13, 246, 253):
    @case(f"a prepared row cut short, type {code}", "CVE-2026-101796", action="prepared")
    def _(p, code=code):
        p.login()
        p.statement(code=code)
        p.read()
        p.rows([b"\0\0"], code=code)


@case("a greeting cut short, every length", "CVE-2026-151083, reading past the greeting", action="connect")
def _(p):
    # The first is the case's; `extra` below tries the others.
    p.send(greeting()[:20], 0)
    p.drain()


@case("a 10 MB server version", "CVE-2014-0001", action="connect", want="any")
def _(p):
    p.login(version=b"8.0" + b"A" * (10 * MIB))
    p.drain()


@case("control characters in the version", "terminal escapes in a server's text", action="connect", want="any")
def _(p):
    p.login(version=b"8.0\x1b]0;owned\x07\x1b[2J\r\nINFO forged log line")
    p.drain()


@case("control characters in an error", "terminal escapes in a server's text")
def _(p):
    p.login()
    p.read()
    p.send(err(b"\x1b]0;owned\x07\x1b[2J\r\nINFO forged log line"), 1)
    p.drain()


@case("a 15 MB error message", "text kept without a limit", memory=120)
def _(p):
    p.login()
    p.read()
    p.send(err(b"A" * (15 * MIB)), 1)
    p.drain()


@case("control characters in a plugin's name", "terminal escapes in a server's text")
def _(p):
    p.greet(plugin=b"evil\x1b[2J\r\nforged" + b"A" * 100000)
    p.read()
    p.send(b"\xfeevil\x1b[2J\r\nforged\0" + NONCE + b"\0")
    p.drain()


@case("a packet that never ends", "16 MiB pieces for ever, past max_packet", memory=300, seconds=12)
def _(p):
    p.login()
    p.read()
    p.send(b"\x01", 1)
    p.send(column())
    piece = b"a" * 0xFFFFFF
    for i in range(400):
        p.raw(b"\xff\xff\xff" + bytes([p.seq]) + piece)
        p.seq = (p.seq + 1) & 255


@case("a 16 MB packet promised, nothing sent", "memory set aside for a promise", memory=60, seconds=9)
def _(p):
    p.login()
    p.read()
    p.raw(b"\xfe\xff\xff\x01")
    time.sleep(6)


@case("packets out of order", "answers that belong to another request")
def _(p):
    p.login()
    p.read()
    p.send(b"\x01", 9)
    p.send(column())
    p.send(text(b"abc"))
    p.send(end())


@case("the old protocol 9", "a greeting from before MySQL 3.21")
def _(p):
    p.send(b"\x09" + b"3.20\0" + struct.pack("<I", 7) + NONCE[:8] + b"\0", 0)
    p.drain()


@case("the connection lost under a statement", "CVE-2017-3302, a statement used after its connection died",
      action="lost-statement", want="ok usable=false")
def _(p):
    p.login()
    p.statement()
    p.read()
    p.sock.close()


# --- what the client sends can't be read as another command

def framed(size):
    def check(p, line):
        sent = [m for m in p.packets if m[:1] == b"\x17"]
        if len(sent) != 1:
            return f"{len(sent)} execute commands arrived, not 1"
        if not sent[0].endswith(lenenc(size) + b"x" * size):
            return "the value's length or bytes are wrong"
        extra = [m[:1] for m in p.packets if m[:1] not in (b"\x16", b"\x17", b"\x19", b"\x01")][1:]
        return f"other commands arrived: {extra}" if extra else None
    return check


for n in (0, 250, 251, 65535, 65536, 0xFFFFFF - 30, *range(0xFFFFFF - 20, 0xFFFFFF + 2), 2 * 0xFFFFFF - 18, 2 * 0xFFFFFF):
    @case(f"sending {n} bytes", "query smuggling, RUSTSEC-2024-0363", action=f"send:{n}", want="ok 1 rows 3 bytes",
          check=framed(n), memory=300)
    def _(p):
        p.login()
        p.statement()
        p.read()
        p.rows([b"\0\0" + text(b"abc")])
        try:
            while True:
                p.read()
        except (EOFError, OSError):
            pass


def certificates():
    def run(*a):
        subprocess.run(["openssl", *a], check=True, capture_output=True)

    def signed(name, subject, san):
        run("req", "-newkey", "rsa:2048", "-nodes", "-keyout", name + ".key", "-out", name + ".csr", "-subj", subject)
        with open(name + ".ext", "w") as f:
            f.write(f"subjectAltName={san}\n")
        run("x509", "-req", "-in", name + ".csr", "-CA", "ca.pem", "-CAkey", "ca.key", "-CAcreateserial", "-days", "2",
            "-extfile", name + ".ext", "-out", name + ".pem")

    run("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "ca.key", "-out", "ca.pem", "-days", "2", "-subj", "/CN=test ca")
    signed("good", "/CN=localhost", "DNS:localhost")
    signed("wrong-host", "/CN=other.example", "DNS:other.example")
    signed("cn-in-org", "/O=\\/CN=localhost/CN=other.example", "DNS:other.example")
    run("req", "-x509", "-newkey", "rsa:2048", "-nodes", "-keyout", "untrusted.key", "-out", "untrusted.pem", "-days", "2",
        "-subj", "/CN=localhost", "-addext", "subjectAltName=DNS:localhost")
    run("genrsa", "-out", "rogue.key", "2048")
    run("rsa", "-in", "rogue.key", "-pubout", "-out", "rogue.pub")


def leaked(got):
    """The password, or something it can be read back from."""
    if SECRET in got:
        return "the password, in the clear"
    for nonce in (NONCE, NONCE + b"\0"):
        mixed = bytes(c ^ nonce[i % len(nonce)] for i, c in enumerate(SECRET + b"\0"))
        if mixed in got:
            return "the password, only mixed with the nonce"
    if hashlib.sha1(SECRET).digest() in got or hashlib.sha256(SECRET).digest() in got:
        return "the password's plain hash"
    return None


def attack(probe, c):
    server = socket.create_server(("127.0.0.1", 0))
    server.settimeout(15)
    peers = []

    def serve():
        try:
            sock, _ = server.accept()
        except OSError:
            return
        peer = Peer(sock)
        peers.append(peer)
        try:
            c["serve"](peer)
        except (OSError, EOFError, ssl.SSLError):
            pass
        try:
            peer.sock.close()
        except OSError:
            pass

    t = threading.Thread(target=serve, daemon=True)
    t.start()
    args = [probe, str(server.getsockname()[1]), c["host"], c["mode"], c["action"]]
    if c["ca"]:
        args.append(os.path.abspath("ca.pem"))
    began = time.monotonic()
    with tempfile.TemporaryFile() as out:
        child = subprocess.Popen(args, stdout=out, stderr=subprocess.STDOUT)
        killer = threading.Timer(c["seconds"] + 5, child.kill)
        killer.start()
        _, status, used = os.wait4(child.pid, 0)
        killer.cancel()
        child.returncode = os.waitstatus_to_exitcode(status)
        took = time.monotonic() - began
        out.seek(0)
        said = out.read()
    t.join(3)
    server.close()
    line = said.decode("utf-8", "replace").rstrip("\n")
    peak = used.ru_maxrss / (MIB if sys.platform == "darwin" else 1024)
    wrong = []
    if child.returncode != 0:
        wrong.append(f"exit {child.returncode}")
    if c["want"] != "any" and not line.startswith(c["want"]):
        wrong.append(f"expected `{c['want']}`")
    if took > c["seconds"]:
        wrong.append(f"took {took:.1f} s")
    if peak > c["memory"]:
        wrong.append(f"used {peak:.0f} MB")
    if re.search(r"[\x00-\x08\x0a-\x1f\x7f]", line):
        wrong.append("printed control characters")
    if len(line) > 4000:
        wrong.append(f"a message of {len(line)} characters")
    if SECRET.decode() in line:
        wrong.append("printed the password")
    if peers:
        lost = leaked(peers[0].got)
        if lost:
            wrong.append("sent " + lost)
        if c["check"]:
            more = c["check"](peers[0], line)
            if more:
                wrong.append(more)
    elif c["want"] != "any" and not c["action"].startswith("nul-"):
        # A bad option may be refused before there's a connection at all.
        wrong.append("never connected")
    return wrong, line, took, peak


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("probe")
    ap.add_argument("-v", action="store_true")
    ap.add_argument("-k", default="")
    o = ap.parse_args()
    probe = os.path.abspath(o.probe)
    whole = greeting()
    for n in list(range(0, len(whole) - 23, 3)):
        CASES.append(dict(name=f"a greeting of {n} bytes", why="CVE-2026-151083, reading past the greeting", action="connect",
                          mode="disabled", want="error", host="127.0.0.1", ca=False, memory=60, check=None, seconds=7,
                          serve=lambda p, n=n: (p.send(whole[:n], 0), p.drain())))
    failed = 0
    ran = 0
    with tempfile.TemporaryDirectory() as d:
        os.chdir(d)
        certificates()
        chosen = [c for c in CASES if o.k in c["name"] + c["why"]]
        with concurrent.futures.ThreadPoolExecutor(4) as pool:
            results = list(pool.map(lambda c: attack(probe, c), chosen))
        for c, (wrong, line, took, peak) in zip(chosen, results):
            ran += 1
            failed += bool(wrong)
            if wrong or o.v:
                print(f"{'FAIL' if wrong else 'ok  '} {c['name']} [{c['why']}]: {'; '.join(wrong)} | {line[:160]!r} {took:.1f}s {peak:.0f}MB", flush=True)
    print(f"{ran} attacks: {ran - failed} stopped, {failed} failed")
    sys.exit(1 if failed else 0)


if __name__ == "__main__":
    main()
