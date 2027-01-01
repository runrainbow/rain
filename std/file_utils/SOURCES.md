# Sources

For `uuid_next`, `file_utils` and `math_next`, written 2026-12-27. What was read, and what was taken from it. Nothing else was opened: not the code these replace, not Crystal's source or documentation, not another library for the same job.

## The web

| Page | Taken from it |
| --- | --- |
| RFC 9562, UUIDs (rfc-editor.org), read through a summarizer in two parts | Variant bits (4.1), version numbers (4.2), method 3 for `v7`'s fraction and its worked example (6.2), the four namespace ids (6.6), the example ids of appendices A and B, used as tests |
| RFC 8141, URNs (rfc-editor.org), the same way | `urn` and `uuid` are compared without regard to case (3.1) |

## This folder

- `PART.md`, `API.txt`, `../BRIEF2.md`: names, behavior, targets, the CVE numbers to keep in mind.
- `given/`: the wording of the "10 characters, not 32, 36 or 45" message, and the tests themselves, which run unchanged but for the drop's name.

## `../shared2`

- `SPEC.md`: ownership, unions, `try`, drop-private names, main types; section 14 says in a few lines what `Uuid`, `FileUtils` and `Math` offer.
- `docs/testing.md`, `docs/manifest.md`, `docs/audit.md` (its start).
- `prelude.txt`: `File`, `Dir`, `IoError`, `Random`, `Duration`, the signatures of `Math` and `RoundingMode`.
- `std/os/os.rn` (the calls the copying is built on), `std/os/random.rn`, `std/core/float.rn` (parts), `std/core/comparable.rn`, `std/alloc/string.rn` (parts), `std/digest/hex.rn`, `std/base64/base64.rn` (its start), and the method lists of `int.rn`, `array.rn` and `static_array.rn`.
- `rain-compiler context` of a file requiring only `json` and `digest`: their signatures. `std/uuid/test/fuzz_test.rn` is in the folder and wasn't opened.

## Worked out here

- The constants of `Math`: computed to 60 digits (Machin's formula for pi, Python's `decimal` for the rest), rounded to the nearest float, compared by their bits.
- Expected values in `math_next/test/functions_test.rn`: known values of the functions, to 15 digits. The Bessel values are as tabulated in Abramowitz and Stegun, chapter 9, from memory; the page wasn't opened.
- What macOS does with a new file named `c/`: tried with a small Python script.

Changed after it was delivered, 2026-12-27, by the session that ordered it: the fixes for two attack reviews (`DESIGN.md` marks the larger ones). That session had seen the ported files; the changes were written from the reviews' findings.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
