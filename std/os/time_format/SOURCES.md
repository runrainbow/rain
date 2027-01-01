# Sources

Written 2026-12-27 from the pages and files below and nothing else.

## Specifications read

| Page | Taken from it |
| --- | --- |
| https://www.rfc-editor.org/rfc/rfc3339.txt, sections 4.3, 5.6, 5.7 | The digits of each field, small `t` and `z`, a space for the `T`, any number of fraction digits, offsets as `hh:mm`, days per month and the leap year rule, what `-00:00` means |
| https://www.rfc-editor.org/rfc/rfc5322.txt, sections 3.2.1, 3.2.2, 3.3, 4.2, 4.3 | Which parts of a mail's date are optional, two-digit hours, four-digit offsets, folding white space, nested comments with quoted pairs, short years, the named zones and their offsets, the military letters |
| https://pubs.opengroup.org/onlinepubs/9799919799/functions/strftime.html | What `%C %e %G %g %j %u %V %w %y` stand for, and that ISO week 1 is the one with January 4 |
| https://en.wikipedia.org/wiki/ISO_8601 | Basic and extended forms, that they aren't mixed, dot or comma before a fraction, `24:00:00`, offsets as `hh`, `hhmm` or `hh:mm` |

They were read through a tool that answers questions about a page in its own
words, so no text, table or sample code was copied.

## Files in `../shared`

- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`: the language, tests,
  `rain.yml`.
- `prelude.txt`: the signatures and comments of `Time`, `Time::Location` and
  the core types. It lists the names `Time.directives` and
  `Time.offset_text` with a comment each; neither was called or followed.
- `std/alloc/string.rn`, `std/alloc/to_s.rn`: how `String`'s byte methods
  behave. `std/core/char.rn`, `int.rn`, `static_array.rn`, `duration.rn` and
  `std/alloc/array.rn`: method lists only.
- `std/base64/base64.rn`, `std/mysql/text_form.rn` and the start of
  `std/mysql/bytes.rn`: the house style for comments and buffers.

`PART.md` and `fuzz_time_test.rn` in this folder gave the behaviour asked for.

## Tried by running it

`Time.new`, `Time.local`, `Time::Location.load` and `.fixed` at the ends of
their ranges, to learn what they accept. None of `Time`'s own writing or
reading methods was called.

## Not looked at

No other time or date library's source, no Crystal source or documentation, no
other part's folder, and nothing under `rain/`. Nothing the brief forbids was
seen by accident.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
