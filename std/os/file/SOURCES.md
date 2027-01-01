# What was read

## Given
- `../BRIEF6.md`, `PART.md`, `API.txt`, `given/*.rn` with their `.stdout`.

## `../shared6`
- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`: the language, tests, `rain.yml`.
- `prelude.txt`: signatures of the types every file sees.
- `std/os/os.rn`: the calls to the system and their error numbers.
- `std/os/io.rn`: `IoError`, its kinds and how it writes paths.
- `std/os/random.rn`, part of `std/os/fiber.rn`: `secure_bytes`, `sleep`, scopes.
- `std/alloc/shared.rn`: how `borrow_mut` waits, and what a panic does to it.
- `std/alloc/array.rn`, `string.rn`, `char.rn`, atomics: signatures and comments.
- `std/compress/unpacker.rn`, `std/compress/test/drip.rn`: what a type that
  includes `Io` looks like, and what its `unread` can do.
- `std/file_utils`: the heads of its tests, for how programs use `File`.

## Known from general knowledge, not looked up
- POSIX: what `open`, `read`, `lseek`, `mkdir`, `rename`, `flock` do.
- UTF-8 (RFC 3629): lengths, overlong forms, surrogates.
- The search of Knuth, Morris and Pratt (the idea; the code is from it, not
  from anyone's program).
- How two threads can each write one value and read the other's, so that at
  least one notices (Dekker's idea; the code is mine).
- The usual traps: planted temporary names, links swapped between a look and
  an opening.

No web page was read, and nothing was downloaded.

## Tried out
Small programs that call `Os` directly, to see what it returns for pipes,
folders, terminals, `/dev/zero`, odd numbers and paths with NUL.

## Seen by accident
- A listing of the session's shared scratch folder
  (`a scratch folder`) printed file names
  that may belong to old copies of std. No file there was opened.
- A compiler warning (L0008) said that a private type I had named `WayBack`
  hides a core type `WayBack`, so the old library has a type of that name.
  Nothing else about it was shown; mine is now `DirWayBack`.
- While trying out `Path`, I also called the old `File.join("", "x")`, which
  gives `/x` where `Path["", "x"]` gives `x`. `PART.md` says one call to
  `Path`, so mine gives `x`.
- Profiles (`sample`) of my own programs show the names of functions in
  Rain's runtime, such as `utf8_lossy` and `rain_str_lines`; no code.
- The old library was run for its times on `bench/`'s work, besides those
  that `PART.md` gives. No code of it was seen.
  One of its results differs from mine: the sum of the positions a block sees
  in `each_byte` (in `DESIGN.md`). It came out of the benchmark's own check,
  and mine was right before I saw it.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
