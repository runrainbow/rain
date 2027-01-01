# Sources

## Specifications

- **`PART.md`**: what each type does, the panics' and errors' words, the limits, and the benchmark's tasks.
- **`API.txt`**: the public names and signatures.
- **`given/`**: our own tests, seeds and expected output. In the copies under each drop's `test/`, only the drop's own `require` was removed: tests are compiled as part of the drop, which may not require itself (E0211).
- **IEEE 754** and the **General Decimal Arithmetic** specification, from general knowledge: halves to even, the smallest floats, the names of rounding modes. No page was opened.

No web page was read, and nothing was downloaded or installed.

## From `../shared4`

- `SPEC.md`, `docs/manifest.md`, `docs/testing.md`, `docs/native.md`: the language, dependencies by path, tests, building.
- `prelude.txt`: what the standard library offers.
- `std/core/int.rn`, `float.rn`, `math.rn`, `hash.rn`, `rounding.rn` and `std/alloc/array.rn`, `string.rn`, `to_s.rn`: what the operations used here do and cost.
- `std/csv` (with its `DESIGN.md` and `SOURCES.md`), `std/crypto/ed25519.rn` and `std/mysql/text_form.rn`: read for the style of files, comments and tests. The small test helper `panic_of` is the one in `std/csv/test`, without its `require`.

## Techniques

All from general knowledge of the published algorithms; no paper or book was opened, and the code was written from the arithmetic, not from anyone's program.

- Long multiplication and division as in Knuth, "The Art of Computer Programming" 2, 4.3.1, with his way to guess a digit of the quotient.
- Karatsuba and Ofman's multiplication, 1962, in the form that takes differences and not sums.
- Dividing by one limb with a ready-made inverse: Möller and Granlund, "Improved division by invariant integers", 2011.
- Division by halves: Burnikel and Ziegler, 1998, as described by Brent and Zimmermann, "Modern Computer Arithmetic", 1.4.3.
- The square root by halves: Zimmermann, "Karatsuba Square Root", 1999.
- Greatest common divisors: Euclid, with Lehmer's shortcut (1938).
- Fractions with small common divisors: Knuth, 4.5.1.
- A 128-bit product from four of 64 bits, and counting set bits by sums of neighbours: both are common knowledge.
- Pi in the benchmark: Gibbons, "Unbounded Spigot Algorithms for the Digits of Pi", 2006.
- Leaving out the zero limbs at the bottom of large powers of ten when converting text. The author knows that GMP does this too, from having heard of it, not from its source; the way it's done here (`Power` in `radix.rn`) was worked out from the arithmetic.

## Programs run

- `python3`, for right answers: its `int`, `fractions` and `decimal` (`against_python/ask.py`). Its source wasn't read.
- `wasmtime`, to run `given/numbers.rn` built for WebAssembly.
- The machine code and LLVM code of this folder's own programs, to see what became of the inner loops (`otool`, `RAIN_DUMP_OPT_IR`), and `sample` and `/usr/bin/time -l` to see where time went.

## Seen by accident

Nothing the rules forbid: not the old libraries for these three types, not Crystal's, not another library's source.

One thing to know about: early on, temporary files went to the session's shared scratch folder outside this one, where other files already were. Only names were seen there (among them `big.rn` and `dapi.txt`), and none of those files was opened. A few of the author's own files had the same names as existing ones and replaced them.

---

`BRIEF4.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared4` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
