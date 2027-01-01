# Sources

Nothing forbidden was opened: not the standard `Http::Client`, no copy of
`std` or `selfhost` outside `../shared`, no other library's source or
documentation, and `context` wasn't run on a file that requires `http`.

## Web pages

Read at rfc-editor.org on 2026-12-27, through a tool that answers questions
about a page, after most of the code was written from what I knew of them;
the section numbers in the comments were checked this way.

- RFC 9112 (HTTP/1.1): the status line (§4); no space before a header's
  colon, and folded lines (§5.1, §5.2); lone CR and LF (§2.2); how a body
  ends, and the same length given twice (§6.1 to §6.3); chunks, extensions
  and trailers (§7.1); bytes no request asked for (§9.2); kept connections
  (§9.3); cut-short bodies, also over TLS (§8, §9.8).
- RFC 9110 (HTTP): control characters in values (§5.5), tokens (§5.6.2),
  which answers have no body (§6.4.1), `host` (§7.2), `content-length`
  (§8.6), idempotent methods and sending again (§9.2.2), CONNECT and TRACE
  (§9.3.6, §9.3.8).
- RFC 3986 (URIs): the authority's end, user, host, port and its empty form
  (§3, §3.2).
- RFC 6874 (IPv6 zones): a zone means nothing to another machine (§1).

The security problems named in PART.md (CVE-2019-9740, -9741, -9947,
CVE-2022-32213, CVE-2023-39326, CVE-2024-27316, CVE-2025-22871) were taken
from its own words and general knowledge of what they are; no patch was
read.

## Files in ../shared

- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`, `docs/requirements.md`,
  `prelude.txt`: the language, its tests and its core library. SPEC.md has a
  few sentences on what the old client does (§14, TLS and HTTPS).
- `std/http/connection.rn`, `std/http/http.rn`: `Connection`, `Request`,
  `Response` and `Server`, which this uses.
- `std/tls/lib.rn`, `std/tls/tls.rn`, `std/os/net.rn`, `std/os/io.rn`,
  `std/os/fiber.rn`, `std/alloc/array.rn`, `std/alloc/string.rn`: what
  reading, waiting and arrays do.
- `std/mysql/`: how a drop and its tests are laid out.

The benchmark was compared with a 10-line Go program that uses Go's
`net/http` as any program would; none of its source was opened.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
