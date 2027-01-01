#!/usr/bin/env python3
"""Makes the certificates the tests use, with the openssl command.

    python3 std/postgres/test/certificates.py FOLDER

They're for these tests only: the keys are in the open. tests/fixtures/postgres
has a set for the fake server, and live.py makes a new one for each run.
"""

import os
import subprocess
import sys


def openssl(folder, *args):
    subprocess.run(["openssl", *args], cwd=folder, check=True, capture_output=True)


def key(folder, name, kind):
    how = {"ec": ["-algorithm", "EC", "-pkeyopt", "ec_paramgen_curve:P-256"],
           "rsa": ["-algorithm", "RSA", "-pkeyopt", "rsa_keygen_bits:2048"],
           "ed25519": ["-algorithm", "ED25519"]}[kind]
    openssl(folder, "genpkey", *how, "-out", name + ".key")
    os.chmod(f"{folder}/{name}.key", 0o600)


def authority(folder, name, kind="ec"):
    key(folder, name, kind)
    openssl(folder, "req", "-x509", "-new", "-key", name + ".key", "-subj", f"/CN=test authority {name}",
            "-days", "7300", "-out", name + ".pem", *([] if kind == "ed25519" else ["-sha256"]),
            "-addext", "keyUsage=critical,keyCertSign,cRLSign",
            *(["-sigopt", "rsa_padding_mode:pss"] if name == "pssca" else []))


def signed(folder, name, subject, names, by="ca", kind="ec", digest="-sha256"):
    key(folder, name, kind)
    openssl(folder, "req", "-new", "-key", name + ".key", "-subj", "/CN=" + subject, "-out", name + ".csr")
    with open(f"{folder}/{name}.ext", "w") as f:
        f.write("basicConstraints=critical,CA:FALSE\n")
        if names:
            f.write("subjectAltName=" + names + "\n")
    openssl(folder, "x509", "-req", "-in", name + ".csr", "-CA", by + ".pem", "-CAkey", by + ".key",
            "-CAcreateserial", *(["-sigopt", "rsa_padding_mode:pss"] if by == "pssca" else []), "-days", "7300", *([digest] if digest else []), "-extfile", name + ".ext",
            "-out", name + ".pem")
    for end in (".csr", ".ext"):
        os.remove(f"{folder}/{name}{end}")


def make(folder):
    os.makedirs(folder, exist_ok=True)
    here = "DNS:localhost,IP:127.0.0.1"
    authority(folder, "ca")
    authority(folder, "other")
    authority(folder, "pssca", "rsa")
    signed(folder, "server", "localhost", here)
    signed(folder, "elsewhere", "elsewhere.example", "DNS:elsewhere.example")
    # Only the common name says localhost.
    signed(folder, "no_names", "localhost", None)
    signed(folder, "client", "certain", None)
    # Signatures with other hashes, which tie a login to TLS in another way.
    signed(folder, "sha384", "localhost", here, digest="-sha384")
    signed(folder, "sha512", "localhost", here, kind="rsa", digest="-sha512")
    signed(folder, "pss", "localhost", here, kind="rsa", digest="-sha256", by="pssca")
    authority(folder, "ed", "ed25519")
    signed(folder, "ed25519", "localhost", here, by="ed", digest=None)
    for f in os.listdir(folder):
        if f.endswith(".srl"):
            os.remove(f"{folder}/{f}")


if __name__ == "__main__":
    make(sys.argv[1])
