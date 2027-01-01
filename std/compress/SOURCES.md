# Sources

What was read to write `compress`, and what was taken from it. Pages were read through a fetching tool that summarizes, on 2026-12-27.

## Public specifications

| Page | Taken from it |
| --- | --- |
| RFC 1950 (rfc-editor.org) | zlib's two header bytes and their check, the dictionary flag, the Adler-32 trailer |
| RFC 1951 (rfc-editor.org) | block types, stored blocks, fixed codes and match lengths, for tests and for deflate's best ratio (258 bytes from two bits) |
| RFC 1952 (rfc-editor.org) | the gzip header's fields and flags, its CRC-16, members, the trailer; CRC-32's definition for the tests' own |
| The zlib manual (zlib.net/manual.html) | signatures, return codes and flush values, window bits, what `Z_FINISH` allows, `deflateBound`, when output room means a flush is done |
| PKWARE's APPNOTE.TXT (pkware.cachefly.net), the first 100,000 characters | the records' layouts, signatures, flags, methods, DOS times, the Zip64 extra field and end records, versions |

The CVEs `PART.md` names (CVE-2018-1002200, CVE-2019-13232, CVE-2024-24789, CVE-2025-61728) are used as it describes them; no patch was read.

## This job's own files

`BRIEF3.md`, `PART.md`, `API.txt` and `given/`. The given tests are in `test/fuzz_test.rn` and `test/tools_test.rn`, with the names changed and more added.

## `../shared3`

- `SPEC.md`, `docs/native.md`, `docs/testing.md`, `docs/manifest.md` and `prelude.txt`: the language and what every file sees.
- `std/crypto/lib.rn` and `std/tls/lib.rn`: how a `lib` block over a system library is written.
- `std/alloc/shared.rn`, `alloc/box.rn`, `alloc/array.rn`, `alloc/string.rn`, `core/pointer.rn`, `core/libc.rn`, `core/atomic.rn`, `os/io.rn`, `os/net.rn`, `to_s.rn`, `crypto/aes_gcm.rn`, `base64.rn` (parts): `Shared`, handles over it, lending arrays to C, `IoError`, escaping characters.
- `std/mysql`, `std/csv` and `std/http/client` (parts): how a drop is split into files and commented. `test/drip.rn` and `panic_of` follow the ones in `std/csv/test`.

## Programs that were run, not read

The system's `gzip`, `zip` and `unzip`, and Python's `gzip`, `zipfile` and `zlib` modules: archives were exchanged with them, some fuzz seeds were made with them, and Python timed zlib alone for comparison. `otool -L` showed that Python uses the same system zlib.

## Anything forbidden

Nothing was seen: no source of this library's older version, of Crystal, or of another compression or archive library, and no header of zlib's. Where zlib's behaviour isn't in the pages above, it was tried out by calling it, or is general knowledge from before this job, as is the habit of some zip readers to allow a gap before the end record.

---

`BRIEF3.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared3` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
