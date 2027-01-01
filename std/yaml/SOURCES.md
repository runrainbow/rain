# What this was written from

Nothing was seen that `BRIEF3.md` forbids: not Rain's old YAML drop, not Crystal's, no other YAML library's source. The old drop wasn't required anywhere, also not by a derived type, so the compiler never printed it. No code was downloaded.

## In the folder

- `PART.md`: the job, every rule about scalars, limits and writing, and the numbers to reach.
- `API.txt`: the interface.
- `given/property_test.rn`, `given/fuzz_test.rn`: the properties and fuzz targets, adapted in `test/property_test.rn` and `test/derived_test.rn`. They derive `Yaml`, which would call the standard drop, so the derived code is written by hand.

## On the web

- https://yaml.org/spec/1.2.2/, read three times through a tool that answers questions about a page. Facts taken: which characters may be in a text and which only in quotes; the escapes in double quotes; how lines fold in plain, quoted and folded scalars; a block scalar's header, how its indentation is found and what happens to the breaks at its end; directives; what `!`, `!!`, `!name!` and `!<...>` stand for; which characters end an anchor's name; what a plain scalar may begin with and where `: ` and ` #` end it; keys on one line, `? ` keys, a single pair in a flow sequence; where tabs may be; collections that begin on their entry's line. No sentence, table or example was copied; the tests' texts are our own.
- No list of security problems was opened. The CVE numbers are `PART.md`'s, and so is what they are about.

## In `shared3`

- `std/json`: `any.rn`, `error.rn` and `converters.rn` were the start of the files of the same names here, changed for the other kinds and words. `builder/bytes.rn` and `builder/numbers.rn` are nearly the same here; times are new. `reader/` gave the idea for how a number becomes a `Float64`, which cites W. D. Clinger, "How to Read Floating Point Numbers Accurately", 1990. Its tests (`test/helper.rn`, `limits_test.rn`, `derived_test.rn`, `any_test.rn`) showed how to lay out ours.
- `SPEC.md` (the parts on ownership, patterns, strings and drops), `docs/testing.md`, `docs/manifest.md`, `docs/diagnostics.md` (L0010): the language and its tools.
- `prelude.txt`, and `std/alloc/string.rn`, `array.rn`, `hash.rn` and `std/core/float.rn`: what's there to call, and what it costs.

---

`BRIEF3.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared3` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
