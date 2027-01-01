# Sources

Written 2026-12-27 by a Claude agent, from `BRIEF2.md`, `PART.md` and `API.txt`.

## Web pages

None was opened.

## From memory, not opened

The ideas below are published and well known. The code was worked out here from the idea, in names and structure of its own, and is tested against a slow, obvious version.

- Gene Myers, "A fast bit-vector algorithm for approximate string matching based on dynamic programming" (Journal of the ACM, 1999): a column of the distance table as two words of +1/-1 bits, and the step to the next column with one addition. Taking the change along the last row out of one block of 64 rows and into the next is from the same paper; Heikki Hyyrö's papers (2001 to 2003) use it for the distance of two whole texts.
- Esko Ukkonen, "Algorithms for approximate string matching" (Information and Control, 1985): a distance within `k` needs only a band of the table's diagonals, narrower on the side away from the last cell.
- Counting a word's bits in parallel (pairs, fours, bytes, then a multiplication) and reversing a word by exchanging neighbours, pairs, fours and so on: folklore, printed in many places.
- CVE-2018-1000657, known from `PART.md` only (a wrong capacity while growing a wrapped ring). No patch was read.

## Files in `../shared2`

- `SPEC.md`: chapters 1 to 8, 10 and 14 (ownership, lent values, unions in generic code, panics, blocks, constants), chapter 12 in part, and the paragraph in chapter 14 on these three drops, which describes their behaviour, not their code.
- `docs/testing.md`, the start of `docs/manifest.md`.
- `prelude.txt`: `Array`, `Hasher`, `Hashable`, `Iterator`, `Atomic`, `Panic`. Its entry for `Deque` has the same signatures as `API.txt`, without comments.
- `std/alloc/array.rn` (what `Array` offers, how comments and examples are written), `std/alloc/range.rn` (what a range means as an index, for `BitArray#slice`), parts of `std/alloc/string.rn` and `std/core/int.rn` (bytes, characters, shifts), `std/core/atomic.rn`, the first lines of a few files in `std/csv`, `std/base64` and `std/uri`, and `std/csv/test/panic_of.rn` (the idea of the tests' `panic_of`).

## Not seen

Neither the drops these replace nor Crystal's, nor any other library for the same job. The old ones were never required, run or printed: `Deque`, `BitArray` and `Levenshtein` don't appear in any program written here.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
