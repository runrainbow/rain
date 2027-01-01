# What this was made from

No source of a PostgreSQL client, server, proxy or connector was opened, nor the headers in `/opt/homebrew/opt/postgresql@19/include`, nor a page quoting such code. Advisory pages were read through a tool that answers questions about a page; it was asked for what went wrong, without code.

## PostgreSQL's documentation (current, version 19)

- Message Flow, Message Formats, Overview: the messages, their order, what each answer may be, SSLRequest, COPY in the extended protocol, what may come unasked.
- SASL Authentication: the names of the methods, the framing, that the user name in SCRAM is passed over, that a password SASLprep refuses is used raw.
- Error and Notice Message Fields: the letters of the fields.
- libpq's Connection Strings and SSL Support: what the `sslmode` words mean, the names of URL fields, `sslrootcert=system`.
- Connections and Authentication settings: the socket's file name, `scram_iterations`.
- Password Authentication: how to move from MD5 to SCRAM.

## RFCs

- 5802 and 7677: SCRAM, its messages, the lowest iteration count, the example the test uses.
- 5929: the `tls-server-end-point` binding, and which hash to use.
- 4013 and 3454: SASLprep and its tables; the examples in the test.

## Unicode

- The Unicode Character Database, version 3.2, and RFC 3454's lists, as Python's `unicodedata` and `stringprep` have them: `test/saslprep_tables.py` writes `saslprep_tables.rn` from them.

## Advisories

- postgresql.org/support/security, its page for version 14, CVE-2021-23222, CVE-2022-41862, CVE-2025-1094.
- jdbc.postgresql.org/security.
- github.com/advisories: searches for pgx, node-postgres, psycopg (none for the driver itself) and postgres in Rust; GHSA-rwhc-7ccg-62mq, GHSA-w38q-8xg6-2cmq, GHSA-hq9p-pm7w-8p54, GHSA-wc9v-mj63-m9g5, GHSA-568q-9fw5-28wf, GHSA-xmrp-424f-vfpx.

## A real server

- PostgreSQL 19.0 (Homebrew), started by `test/server.py`: its answers, the types in `pg_type` (`type_names.rn` lists them), and the recordings in `tests/fixtures/postgres/session.hex` and `login.hex`.

## Rain

- `std/mysql`: its source read whole, its tests in part. Its shapes, the style of its docs, and parts of its helpers are Rain's own and were used again: `bytes.rn`, the fake server's outline, the fuzz test's dice, `peak_memory`, the outline of `live.py` and `run.py`.
- `std/tls`: read; `Socket#server_end_point` was added to it (std/tls/SOURCES.md).
- `std/crypto` (PBKDF2, constant-time comparison), `std/digest`, `std/base64`, `std/uri`, and `std/os` for sockets, files and random bytes.
- `docs/manifest.md`, `docs/testing.md`, parts of `SPEC.md`; `bench/mysql/bench.rn` and `run.py` (not `bench.c`).
- Reflect's `rain.yml`, for the capabilities it already has.
