# Sources

What the option parser and the string scanner were written from (2026-12-27).

## The task

- `../BRIEF2.md`, `PART.md`, `API.txt` and everything in `given/`: the behaviour, the public names, the speed today, and the expected output of the two examples. `inspect` of the scanner was designed to fit `given/lexer.stdout`.

## Public specifications

No web page was opened. `PART.md` states the rules it takes from POSIX (XBD chapter 12, utility conventions: one-character options, options grouped after one `-`, option-arguments, `--`) and from GNU's long options (`--name=value`, optional values only attached), and was enough. Where it goes beyond or against them (a needed value may be `--`, an optional one may be the next argument), `PART.md` was followed.

## Files in `../shared2`

- `SPEC.md`: chapters 1 to 8, 10, 11 and 14, for ownership, unions, blocks, privacy and naming.
- `prelude.txt`: `Pattern`, `Regex`, `RegexMatch`, `Error`.
- `std/alloc/string.rn`, `array.rn`, `shared.rn`, `box.rn`, `to_s.rn` and `std/core/char.rn`: which methods there are and what they cost. `Char#escaped` is what error messages are escaped with.
- `std/alloc/regex.rn`: `match_chars` and what it calls, for what a search from a position costs.
- `std/csv/csv.rn`, `std/csv/test/fuzz_test.rn`, `std/csv/test/panic_of.rn`: the style of comments and tests. The helper `panic_of` in both `test/helper.rn` is that file's.
- `docs/testing.md`, `docs/manifest.md`.

## Not seen

The code being replaced, Crystal's source or documentation, and the source of any other option parser or string scanner. `../shared2/std` has folders called `option_parser` and `string_scanner`; their files were listed by name, not opened, and are only the two fuzz tests that `given/` holds too. `rain-compiler context` was run only on files that require the new drops.

Some comments in the files above mention Crystal (which names follow it, how a regex's groups behave in `split`). Nothing in them is about these two parts, except that `Pattern`'s documentation names `StringScanner` as the user of `match_chars`.

Changed after it was delivered, 2026-12-27, by the session that ordered it: the fixes for two attack reviews (`DESIGN.md` marks the larger ones). That session had seen the ported files; the changes were written from the reviews' findings.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
