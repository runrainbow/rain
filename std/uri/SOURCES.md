# What this drop was written from

## Given with the task

- `BRIEF.md`, `PART.md`, `API.txt`: the rules, the behaviour wanted, the interface.
- `security_test.rn`, `helpers_test.rn`, `fuzz_test.rn`, `http_params_test.rn`: the given tests. Some of their comments mention Crystal and where a test came from; they hold no library code. The copies in `test/` differ in names only.

## Pages read

- RFC 3986 (rfc-editor.org), §5.2.4, §5.4.1 and §5.4.2, on 2026-12-27: the examples of references and of dot segments, used as test cases.
- RFC 3492 (rfc-editor.org), §7.1, on 2026-12-27: the sample strings, used as test cases. The RFC's sample C code wasn't asked for or used.

Nothing else was opened on the web.

## Standards used from memory

The code was written from general knowledge of these, without opening them:

- RFC 3986: the grammar of the parts, reserved and unreserved characters (§2.2, §2.3), resolving a reference (§5.2.2), dot segments (§5.2.4), normalization (§6.2.2).
- RFC 6874: a zone in an IPv6 host, its `%` written `%25`.
- RFC 3492: the numbers of §5, and how bias and thresholds are worked out (§3.3, §3.4, §6.1). These formulas are the standard; any implementation has them.
- WHATWG URL: the forbidden domain code points, splitting a form at `&` and at the first `=`, dropping blanks around a URL.
- Unicode 16.0: the list of characters whose NFKC form holds a character no host may have was worked out with the `unicodedata` module of this Mac's Python (its data, not a library's code).
- Descriptions of security problems: those `PART.md` names, and CVE-2019-9636, CVE-2019-10160, CVE-2023-24329, CVE-2024-11168, CVE-2024-22243, CVE-2022-27780. No patches.

I know of other URL libraries from training, as `BRIEF.md` expects. None was opened, and none was followed on purpose.

## From `../shared`

- `SPEC.md`: the language (most of §1–8 and §10–15). Its §14 has a few sentences on what the drop this replaces does; no code.
- `docs/testing.md`, `docs/manifest.md`, `docs/native.md` (what is inlined, and when).
- `prelude.txt`: signatures.
- `std/alloc/string.rn`, `std/alloc/array.rn` (signatures and comments), `std/alloc/hash.rn` (how it finds a key), `std/core/char.rn`, and excerpts of `std/base64/base64.rn`, `std/mysql/text_form.rn`, `std/mysql/bytes.rn`, `std/os/channel.rn`, `std/core/atomic.rn`, `std/alloc/shared.rn`: for how Rain is written, and what its calls cost. Nothing was copied.
- `rain-compiler context` on a file that requires only `json`: that drop's interface.

## Seen by accident

Nothing that the rules forbid.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
