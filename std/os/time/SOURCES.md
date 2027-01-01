# What this was written from

## Specifications

- **RFC 9636** (TZif), read on the RFC Editor's site: the header and its six counts, the two blocks, which version has 8-byte times, transitions strictly in order, names ending in NUL, offsets a zone may have, what holds before the first transition (type 0) and after the last (the footer), the footer's hours up to 167 either way, and summer time all year round.
- **POSIX.1-2024**, base definitions, chapter 8, `TZ`: the rule's grammar, `Jn` / `n` / `Mm.w.d`, 02:00:00 as the default time, one hour as the default for summer time.
- **ISO 8601** weeks, from general knowledge: they begin on Monday, and week 1 has the year's first Thursday.
- The Gregorian calendar's arithmetic (400 years are 146,097 days; counting the year from March so that the leap day is last) is general knowledge, worked out again here and tested against counting day by day.
- Manual pages on this Mac: `man 5 tzfile`, `man zdump`.

## In this part's folder and `../shared6`

- `BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md`: what to make.
- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`, `prelude.txt`: the language, tests, capabilities and what types there are.
- `std/core/duration.rn` (what a `Duration` holds and how it clamps), `std/os/os.rn` (the calls to the system), `std/os/io.rn` (how a message shows text from outside), `std/alloc/shared.rn` (`Shared`), `std/uuid` (the style of comments and examples), one line of `std/http/cookie/instant.rn` found by a search (how it uses `Time`).
- `std/os/time_format.rn` and `std/os/time_format/` with its tests: what they need of `Time`, and the two lines in `with_format/time_format.patch`.

## Programs run for right answers

- `python3`'s `zoneinfo` and `datetime`, `zdump -v`, `date` (what paths in `TZ` mean), and `zic` on the Mac's own `tzdata.zi`. They were run, not read.

## Seen by accident

One panic in a test showed one line of the standard library outside `../shared6/std/os`, `def abs : Int64 = self < 0 ? -self : self` in `std/core/int.rn`. It isn't about time, and nothing was taken from it.

Nothing else the brief forbids was opened, searched or shown: nothing else in `projects`, nothing of Crystal, and no other library's source for times and zones. Nothing was downloaded, installed or sent.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
