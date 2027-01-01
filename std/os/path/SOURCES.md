# Sources

## A slip against the rules (2026-12-27)

A test of mine, "links in circles, on real files", held the pattern
`**/../` twelve times over, followed by `**/*.rn`, in a folder in `/tmp`. Each
`..` climbs one folder, so from the fourth or so it stood at `/`, and `**/`
then walked the real disk. It ran twice before I saw it: for about two
minutes and for 12 seconds, both stopped by me. So the test program asked the
system for the names in folders all over this Mac, and those may have included
folders `BRIEF6.md` says never to list (`rain/`, other parts, `~/.claude`). I
don't know which it got to.

- It only listed names and asked for file kinds; it opened no file's contents.
- It printed none of them, wrote none down, and was stopped before it returned.
  I saw no name from it, and nothing here was taken from it.
- That pattern now runs in `rain test`'s in-memory files, three deep in a
  folder made for it. The two tests that still use real files (links in
  circles, a folder without read permission) have no `..` in a pattern and no
  link that leads out of their own folder.

Two smaller slips the same evening, both from a scratch folder that turned out
to be shared with other parts' agents:

- From 22:28 to 22:40 my commands went through a wrapper script there that I
  took for mine, but which `tls5`'s agent had put back after I wrote over it
  at 22:28:04. So in that time my drop was checked and tested with `shared5`'s
  compiler, and its cache entries went to `tls5/.cache`. Everything was run
  again afterwards with `shared6`'s compiler and my own cache.
- `sample` failed to write its file once, and I printed the one that lay there
  instead: a profile of another part's program (`option_parser_next`), with
  the names of some of its functions (`find`, `read!`, `parse!`, `narrow!`,
  `name_size`) and no code. It has nothing to do with paths.

## Read on the web (2026-12-27)

- Microsoft, "File path formats on Windows systems": what a share and a
  device path are, that `..` stops at the root, that `\\?\` skips Windows' own
  normalizing, what it trims. The sample code there wasn't used.
- Microsoft, "Naming Files, Paths, and Namespaces": the characters names can't
  have, paths relative to a drive, the `\??\` namespace.
- POSIX, Shell Command Language, 2.13 "Pattern Matching Notation": sets, that
  separators are found before sets, names that start with a period.
- POSIX, `dirname`: which separators count.
- Rob Pike, "Lexical File Names in Plan 9": the rules for cleaning a name.

From memory: what CVE-2023-45283 and CVE-2023-45284 say went wrong with `\??\`
and device names (the descriptions, not the fixes). CVE-2022-41722 is in
`PART.md`.

## In `../shared6`

- `SPEC.md`, `docs/testing.md`, `docs/manifest.md`, `docs/native.md` (what is
  inlined), `docs/dev.md` (a search only), `prelude.txt`: the language and its
  tools.
- `std/os/os.rn`: what `Os` offers and its comments.
- `std/alloc/string.rn`, `std/alloc/array.rn`, `std/core/int.rn`,
  `std/core/char.rn`: which methods there are.
- `std/levenshtein`, and parts of `std/uri`, `std/csv/test/panic_of.rn` and
  `std/file_utils/test/tree.rn`: how code and tests are written there.

## Programs run for answers

- `python3`, `posixpath.normpath`: 20,000 made-up paths; `os.walk`: its time.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
