# What this was made from

Nothing the brief forbids was seen: neither the old `Json`, nor Crystal's, nor any other JSON library's source. `require "json"` was never written, and `context` was only run on a file that requires this drop. Of `../shared2/std/json` only the file names were listed (a `test/` folder); nothing in it was opened.

## Given

- `../BRIEF2.md`, `PART.md`, `API.txt`: the rules, the behaviour and the interface.
- `given/*.rn`: how it's used, and which properties to test.

## On the web

- RFC 8259, https://www.rfc-editor.org/rfc/rfc8259.txt: the grammar, which characters are white space, which escapes there are, how characters past U+FFFF are escaped as two, that repeated names and limits are left to the reader. RFC 3339 wasn't opened: `Time` in the prelude reads and writes it.

## In `../shared2`

- `SPEC.md`: ownership, structs and enums, blocks, privacy, tests, numbers, and what it says of JSON in §14.
- `docs/testing.md` (fuzz tests, their corpus, properties), `docs/manifest.md`, `docs/native.md` (when functions are inlined, how a drop is split into units, stacks and the depth limit).
- `prelude.txt`: signatures of `String`, `Array`, `Hash`, `Time`, `Float64`.
- `std/alloc/{string,array,hash,to_s}.rn`, `std/core/{int,float,pointer,core,replace}.rn`: what the calls used here cost and check.
- `std/csv/{builder,lexer}.rn`: that looking over a text first and copying it after is quicker than both at once, and that small functions are what gets inlined. `std/uri/encoding.rn`: an output array that is resized and then written into.
- `std/csv/test/{fuzz_test,panic_of}.rn`: how std's tests are laid out, and `call_catching` to test a panic.

## From general knowledge

- W. D. Clinger, "How to read floating point numbers accurately" (1990): a number of at most 53 bits times or divided by a power of ten up to 10^22 is one operation on exact values, so it's rounded once.
- A number halfway between two neighbouring Float64s has at most 767 significant digits; any two decimals of at most 15 digits are different Float64s. Both follow from the format.
- The CVEs `PART.md` names, as it describes them.

## Checked against

Python's `float` (its results, not its source) gave the expected bits for 248,964 numbers: random bit patterns, random decimals, exact halfway cases and ones just beside them, huge exponents.

Changed after it was delivered, 2026-12-27, by the session that ordered it: the fixes for two attack reviews (`DESIGN.md` marks the larger ones). That session had seen the ported files; the changes were written from the reviews' findings.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
