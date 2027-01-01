# Sources

Written from the brief (`BRIEF5.md`, `PART.md`, `API.txt`) and these, read on 2026-12-27.

**bcrypt**

- Niels Provos and David Mazières, "A Future-Adaptable Password Scheme", USENIX 1999, the HTML at usenix.org (`provos_html/node4.html` and `node5.html`), read as summaries: the setup with cost, salt and key; that the salt's halves are mixed in by turns, on through the boxes; the text encrypted 64 times. The order inside the loop (key, then salt) was settled by the test vectors.
- Bruce Schneier, "Description of a New Variable-Length Key, 64-bit Block Cipher (Blowfish)", schneier.com, read as a summary: the rounds, the function F, how the subkeys are replaced.
- Search results, not the pages, on CVE-2011-2483 (oss-security, June and July 2011; Red Hat's entry): what the sign extension did, and what `$2x$` and `$2y$` mean. NVD's own page came back empty.
- Search results on OpenBSD's length bug (oss-security, January 2012; the `misc@openbsd.org` announcement): a password of 260 bytes counted as 4. `$2b$`.
- Search results on Okta's advisory of 2024-11-01: a name of 52 characters filled bcrypt's 72 bytes.
- The digits of pi in `blowfish_tables.rn`, and the vectors in the given tests.

Two of those searches listed source files of other bcrypts by name (OpenBSD's, libxcrypt's, passlib's). None was opened, and no code of theirs was shown.

**PBKDF2**

- RFC 8018, sections 4 and 5.2, rfc-editor.org, read as a summary: parameters, limits, advice on salts.
- OpenSSL 3.5.9's manual pages on this Mac: `PKCS5_PBKDF2_HMAC(3)` and `ERR_set_mark(3)`.
- RFC 6070's and RFC 7914's vectors, from the given test.

**Advice in the docs**

- OWASP, Password Storage Cheat Sheet: bcrypt at 10 or more; PBKDF2 at 600,000 (SHA-256), 220,000 (SHA-512) and 1,400,000 (SHA-1); Argon2id and scrypt first, PBKDF2 for FIPS 140; what hashing a password before bcrypt can do.

**Rain**, from `../shared5`

- `SPEC.md` (ownership, numbers, collections, errors and panics, memory, C), `docs/testing.md`, `docs/manifest.md`, `docs/native.md` (which checks the compiler leaves out, inlining, unwinding).
- `prelude.txt`; `std/alloc/array.rn` (`wipe!`, `resize!`), `std/alloc/string.rn` (the byte methods), `std/core/atomic.rn`, `static_array.rn`, `pointer.rn`; `std/digest/digest.rn` (`Algorithm`; `constant_time_equal?` was on the page too: it's the same or-and-xor loop, over arrays); `std/base64/base64.rn` and `std/compress/bytes.rn` (how arrays are given to C).
- `given/aes_gcm.rn`, `given/ed25519.rn`, `given/lib.rn` for the style. `src/aes_gcm.rn`, `error.rn`, `lib.rn` and `blowfish_tables.rn` are copies of the given files, with the drop's outside name in their examples.

**Programs run, to compare with:** `/usr/sbin/htpasswd` (Apache's bcrypt), Python 3.14's `hashlib.pbkdf2_hmac`, `wasmtime`.

Not seen: the old `crypto` drop, Crystal's source or docs, or any other library's source for this. bcrypt is well known, and I know implementations of it from training; this one was put together from the descriptions above, with its own structure and names.

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
