# Where this came from

Written on 2026-12-27 by an agent (Claude) from the brief and public
specifications. I opened none of what the brief forbids, and saw none of it
by accident.

## In this folder and `../BRIEF.md`

- `BRIEF.md`, `PART.md`, `API.txt`: the rules, the names and signatures,
  what they do, the messages and the speed targets.
- `cookie_security_test.rn`, `fuzz_excerpt.rn`: read first, and run as
  `test/cookie_security_test.rn` and `test/fuzz_test.rn`. Changed only in the
  drop's name, without what needs `Request` or `Response`, and without four
  `.clone`s `rain fix` found unneeded. The excerpt
  uses a helper, `strings_of`, that wasn't in it; the one there is mine.

## Pages read on the web

Each was read as a summary of its facts made by the fetching tool, not as
the whole text.

- RFC 6265, <https://www.rfc-editor.org/rfc/rfc6265.txt>, §4.1.1, §5.1–5.2,
  §8.6: which bytes a value and an attribute hold, splitting at `;` and the
  first `=`, trimming, that an empty name is refused, the leading dot and
  lowercasing of `Domain`, digits of `Max-Age`, why cookies of a sibling
  domain can't be told apart.
- draft-ietf-httpbis-rfc6265bis-20,
  <https://datatracker.ietf.org/doc/html/draft-ietf-httpbis-rfc6265bis-20>:
  the two prefixes and that they match in any case, `SameSite`'s three words,
  400 days.
- RFC 9110, <https://www.rfc-editor.org/rfc/rfc9110.html>, §5.6.2, §5.6.3,
  §5.6.7: a token's characters, optional whitespace is space and tab, the
  three date forms.
- RFC 5322, <https://www.rfc-editor.org/rfc/rfc5322.html>, §3.3, §4.3: the
  American zone names with their offsets, `+hhmm`, optional seconds.
- RFC 1123, <https://www.rfc-editor.org/rfc/rfc1123.txt>, §2.1, and RFC 952,
  <https://www.rfc-editor.org/rfc/rfc952.txt>: labels may start with a digit
  and may not start or end with a hyphen; an address is told from a name by
  its form.
- PortSwigger's research article "Cookie Chaos",
  <https://portswigger.net/research/cookie-chaos-how-to-bypass-host-and-secure-cookie-prefixes>:
  Unicode blanks before a prefix, and the old `$Version` syntax. Two tests
  in `test/attack_test.rn` are of these.
- Search results with short descriptions of CVE-2022-40958, CVE-2023-23934,
  CVE-2022-36032, CVE-2020-7070 and CVE-2025-58186: nameless cookies, decoded
  names, very many cookies. (The NVD page for CVE-2024-47764 didn't load; its
  test rests on what `PART.md` and general knowledge say of it.)

## From general knowledge, not looked up

- Howard Hinnant's `civil_from_days` ("chrono-Compatible Low-Level Date
  Algorithms"), a published algorithm, for the date of a count of days in
  `format_time`. Written from memory of the method, and checked against
  `Time` on every day of 400 years.
- The length limits of a domain name and its labels (RFC 1035 §2.3.4: 63 and
  255 bytes with length bytes, so 253 as text).
- That lowercasing by Unicode's rules turns U+212A into `k`, and U+017F is a
  form of `s`.

## In `../shared`

- `SPEC.md`: the language. `prelude.txt`: `Time`, `Duration`, `Hash`, `Error`.
- `docs/testing.md`, `docs/native.md` (what is inlined, how values are laid
  out, how strings are kept), `docs/manifest.md`, `docs/audit.md`.
- `std/alloc/string.rn`, `std/alloc/hash.rn`: what the methods used here do
  and cost. Lists of signatures of `std/alloc/array.rn`,
  `std/alloc/static_array.rn`, `std/core/static_array.rn`, `std/core/int.rn`.
- `std/mysql/options.rn`, `std/mysql/test/helper.rn`,
  `std/mysql/test/fuzz_test.rn`, `std/base64/base64.rn`: only for the style
  of comments, doc examples and tests. The names of the files in `std/http`
  were listed; none was opened, though a search for how byte literals are
  written ran over them and showed no line of theirs.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
