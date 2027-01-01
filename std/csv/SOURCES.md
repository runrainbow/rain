# Sources

## Specifications

- **RFC 4180** (Common Format and MIME Type for CSV Files): the format itself, meaning rows, optional quotes, doubled quotes, and line ends and separators inside quotes. Used from general knowledge of the RFC; no page was opened.
- **RFC 3629** (UTF-8), from general knowledge too: which bytes begin a character, and that no such byte occurs inside another. Finding the separator and the quote by their first byte relies on it.
- **`PART.md`**: everything the RFC leaves open, with the error messages and their places.
- **`API.txt`**: the public names and signatures.
- **`fuzz_test.rn`, `report.rn`, `report.stdout`**: the given tests. Only the drop's name was changed in them, and the fuzz test's `require` was removed (it's compiled as part of the drop, which may not require itself).

No web page was read, and nothing was downloaded.

## From `../shared`

- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`, `docs/native.md`: the language, tests, dependencies by path, building and profiling.
- `prelude.txt`: what the standard library offers.
- `std/alloc/string.rn`, `std/alloc/array.rn`, `std/core/char.rn`, `std/core/int.rn`, `std/core/pointer.rn`, `std/os/io.rn`: what the operations used here do and cost.
- `std/mysql` (its bytes, rows and errors) and `std/digest/hex.rn`: read for the style of comments and errors. No code was taken from them.

## Techniques

- Finding a byte in a 64-bit word without looking at each (setting the high bit of every zero byte after an xor) is widely known. The form here is the exact one, without false marks after a true one, and was derived again in the comment beside it.

## Programs run and looked at

- The machine code of this drop's own benchmark, to see what the compiler inlined. The listing also has the compiler's runtime functions that cut and drop strings.
- Go's `encoding/csv` was **run**, not read: a small program in `.cache/go`, using the Go installed here, times its reader and writer on the benchmark's data. The Mac was busy with other work, and that shows by how much its times were stretched against those in `PART.md`. Its source and documentation weren't opened.

## Seen by accident

Nothing the rules forbid: not the old `Csv`, not Crystal's source or documentation, not another CSV library's source.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
