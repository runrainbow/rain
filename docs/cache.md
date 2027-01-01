# The cache and trimming it

Builds keep what they make in the cache directory: `$RAIN_CACHE_DIR`, else `$XDG_CACHE_HOME/rain`, else `~/.cache/rain` (private to its user, docs/native.md "Cache"). Many compilers share it at once: an installed `rain`, and every build of the compiler someone is working on. Nothing in it is needed for correctness: an entry that's missing is made again. Until 2026-11-03 nothing was ever removed (the shared cache had grown to 17 GB); now unused entries are trimmed, automatically once a day and with `rain cache trim`. The code is `crates/driver/src/cache.rs` (rules and registry) and `cache_cmd.rs` (the command).

## Layout

| Folder | Entries | Owner |
| --- | --- | --- |
| `objects/` | `KEY.o` per codegen unit, `rt-KEY.o` the runtime and `rt-KEY/rain_rt.c` its source, `exports-KEY.txt` a library's symbol list | shared |
| `libs/ID/` | `NAME-KEY.json` per compiled drop (its units' objects and interface) | compiler build `ID` |
| `check/ID/` | `HASH.json` and `HASH.bodies` per project (`HASH-test.*` for `rain test`): docs/check-cache.md | compiler build `ID` |
| `interfaces/ID/` | `NAME-KEY.json` and `NAME-KEY.bin` per drop another drop requires: its interface file (docs/interfaces.md) | compiler build `ID` |
| `units/ID/` | `PREKEY.json` per codegen unit's pre-key: its IR key and the symbols its IR mentions (docs/native.md, "Units known without their IR") | compiler build `ID` |
| `run/SLOT/` | `rain run`'s binary (`NAME`), one folder per program and flavor | shared |
| `test/SLOT/` | `rain test`'s binary, one folder per program and flavor; `test/HASH.json` each project's results (`--affected`) | shared |
| `index/HASH/` | `index.db` (with SQLite's `-wal` and `-shm`) per drop: its definition index and `rain test --cached`'s results (docs/index.md) | shared |
| `ripple/HASH/` | `ripple.db` per drop: `rain ripple`'s list, where it starts and its review marks (docs/ripple.md) | shared, never trimmed automatically |
| `links/HASH` | the last link of each output | shared |
| `builds/KEY.json` | the last build of each output ("Unchanged rebuilds" in docs/native.md) | shared |
| `triples/KEY` | a C compiler's target triple | shared |
| `ids/ID` | a compiler build: its id and path; the file's time is when it last ran | shared |
| `dev/PID/` | a running `rain dev`'s builds and patches | process `PID` |
| `setup-PID/` | a running `rain setup`'s program | process `PID` |
| `git/repos/`, `git/checkouts/` | git dependencies' clones, and their files per commit (docs/manifest.md) | shared, never trimmed automatically |
| `trash/` | what a trim is removing | the trim |
| `last-trim`, `trim.lock` | when the last trim ran and what it freed; the trim lock | |

Partial writes (`.NAME.PID.N.tmp`, `NAME.PID.tmp`, `KEY.tmpPID`, `.rt-KEY.PID.o`, a checkout's `NAME.tmp/`, a link's `.rain-link-PID/`) can appear in any of these folders while something is written.

Anything else (`sources/`, a file someone put there, a folder of a newer Rain this one doesn't know) is listed by `rain cache` as not Rain's and never removed.

**Compiler builds.** A build of the compiler is identified by its version and a hash of what it was built from (`cache::compiler_id`, which docs/check-cache.md's records and the library keys use; `RAIN_COMPILER_SOURCE`, crates/driver/build.rs): the text of every file under each crate's `src/` and its `Cargo.toml` and `build.rs`, `std/`, `runtime/`, `crates/diagnostics/explain/`, the workspace's `Cargo.toml` and `Cargo.lock` and `rust-toolchain.toml`, with `rustc -vV`, the target and the profile. So the same source built again, or on another machine with the same toolchain, has the same identity and keeps its caches, and a compiler built from other code never trusts another's records. *Since 2026-12-16 (phase 1 of the plan for Rain and agents); before, the binary's size and modification time, which every rebuild changed.* `ID` is the first 16 hex digits of its SHA-256. Each process that uses the cache records, at most once an hour, that its build ran: `ids/ID`'s modification time. Entries only one build can use, because their key or contents name it, live in that build's folder: a library (its key includes the build, since another build may name its helpers differently), `rain check`'s records (only the build that wrote them trusts them), interface files (their trees and bodies are this build's) and units' pre-key records (a pre-key hashes the build). Objects are keyed by their IR, so builds share them, and are shared entries. Libraries and check records written before 2026-11-03 sit straight in `libs/` and `check/` and count as shared.

**`run/` and `test/`.** The folder (`SLOT`) is a hash of the command, the program's path and its flavor (dev or release, sanitizer, WASM), not the compiler version, C compiler or ABI, so a rebuild by any compiler replaces the binary instead of adding one beside it. The binary is replaced by a rename (it's linked in a private folder under its final name, as before), so a program that's running keeps its file. `rain test` starts its test servers from a hard link of its own (`NAME.PID.pin`, made from the binary this run built or kept, and checked to be that file), so another `rain test` of the same project replacing the binary meanwhile can't hand it a different program; the pin is removed when the run ends, and pins of runs that ended without removing theirs are removed by the next run.

## Last used

Each entry's modification time is when it was last used. A lookup that finds an entry (an object, a library and each object it lists, a check record and its bodies, a build or link record, a triple, test results, a `run/` or `test/` folder, a git checkout) sets it to now if it was set over an hour ago (`cache::REFRESH`); otherwise the hit only reads, as before (the lookups were `stat`s already; they now read the time from the same call). A file is opened read-only to set its time, so a binary that's running can be marked. Binaries themselves aren't marked (the link record compares their time); their folder is.

## Rules

A trim removes an entry when one of these says so, and never when it changed in the last two hours (`cache::MIN_AGE`), whatever the rule. Since a hit marks an entry at most an hour after the last mark, anything used in the last hour has changed in the last two, so a build never loses an entry it just looked up (see "Safety" for the rest).

1. **Leftover:** a partial write, a `dev/PID/` or `setup-PID/` folder whose process is gone (never while it runs, however old), and anything in `trash/`.
2. **Compiler:** an entry in `libs/ID/` or `check/ID/` whose build hasn't run for a day (`cache::GONE_AFTER`), or has no record in `ids/`. Nothing else can use it.
3. **Age:** an entry unused for 5 days (`cache::MAX_AGE_DAYS`; `--older-than DAYS`).
4. **Size:** with `--max-size SIZE`, then the least recently used entries until the rest of the trimmable entries total at most SIZE. Entries changed in the last two hours, running processes' folders and (without `--git`) `git/` stay, so the cache can stay above SIZE.

`git/` is never trimmed automatically: losing a checkout means fetching it again, or a failed build offline. `rain cache trim --git` applies the rules to it too. The same goes for `ripple/` (`rain ripple`'s lists and review marks, which can't be made again): no trim removes them unless it's given `--git`. An empty identity folder of a build that's gone is removed with its last entry.

## Automatic trims

Any command that uses the cache stats `last-trim` once when it starts. When it was set over a day ago (`cache::AUTO_EVERY`), the command sets it to now (so the commands running alongside don't start one too) and starts `rain cache trim --auto` in the background through `sh … &` (not as its own child: `rain run` becomes the program, which may wait for any child it has). That trim gives way if another holds the lock, uses the default rules, and records what it freed in `last-trim`. A cache without `last-trim` gets one, so its first automatic trim is a day after its first use. `RAIN_CACHE_AUTO_TRIM=0` (or `off`, `false`, `no`) turns automatic trims off; `rain cache trim` still works.

## `rain cache`

`rain cache` (or `rain cache status`) prints each folder's size on disk and entry count, what isn't Rain's, how many compiler builds are known and how many ran in the last day, whether automatic trims are on and when the last trim ran, and what an automatic trim would free now, per rule. It only reads: no entry is marked, no compiler build recorded, no trim started, and a missing cache directory isn't made (`crates/driver/tests/cache.rs`, `status_and_dry_runs_only_read`, compares every path's size and time before and after).

```
$ rain cache          # the shared cache on 2026-11-03, before any trim
cache: /Users/you/.cache/rain
  objects           5.1 GiB    77863  compiled units and the runtime
  libs            442.3 MiB     4286  compiled drops' units and interfaces
  check             1.8 GiB     9660  rain check's records and saved bodies
  run               6.7 GiB     8596  rain run's binaries
  test              3.1 GiB     3364  rain test's binaries and results
  links            11.8 MiB     3021  the last link of each output
  builds           34.3 MiB     8010  the last build of each output
  triples           4.0 KiB        1  C compilers' target triples
  ids                   0 B        0  compiler builds and when each last ran
  dev               1.8 MiB        1  running rain dev sessions' builds
  git/repos             0 B        0  git dependencies' clones (trimmed only with --git)
  git/checkouts         0 B        0  git dependencies' files, per commit (trimmed only with --git)
  total            17.2 GiB   114802
  not Rain's, left alone: 1 (sources), 31.5 MiB
compiler builds: 0 known, 0 ran in the last day
automatic trim: on (at most daily; RAIN_CACHE_AUTO_TRIM=0 turns it off); no trim yet
an automatic trim now would free 1.3 GiB (10354 entries):
     2.4 MiB         6 entries  leftovers (partial writes, ended processes, trash)
     1.3 GiB     10348 entries  unused for 5 days
```

`rain cache trim [--dry-run] [--older-than DAYS] [--max-size SIZE] [--git]` trims now (waiting for a trim that's running) and prints what it freed per rule; `--dry-run` only reads and prints what would go. SIZE is bytes or a number with `K`, `M`, `G` or `T` (powers of 1024; `GB` and `GiB` mean the same). There is no `rain cache clean`: `rain cache trim --older-than 0 --git` removes everything that isn't in use.

With `--format=json`:

- `rain cache`: `{"version":1,"dir","folders":[{"folder","about","bytes","entries","auto"}],"other":[{"path","bytes"}],"total":{"bytes","entries"},"compilers":{"known","ran_in_the_last_day"},"auto_trim":{"enabled","last":null|{"at","trimmed","auto","entries","bytes"}},"auto_trim_would_free":TALLY}`
- `rain cache trim`: `{"version":1,"dir","dry_run","freed"|"would_free":TALLY}`

where TALLY is `{"entries","bytes","rules":{"leftover","compiler","age","size":{"entries","bytes"}}}` and `at` is seconds since 1970.

## Safety

- **Two lines of defense.** Entries used in the last hour are never removed (above). And every reader treats an entry that's gone as a miss and makes it again:
  - objects and libraries: a build whose link fails because an object it found is gone, or whose output folder went, builds again (up to three times; `native::build_inner`);
  - `rain run`: a binary removed before it starts is built again; `rain test`: the pin is made only from the file the build made or checked, else it builds again;
  - check records and saved bodies, build and link records, triples, test results: a missing or mismatched file was already a miss;
  - interface files: a missing, damaged or out-of-date one reads its drop from source, and the whole file is read at once, so it can't go between its parts; a unit's pre-key record whose object is gone is a miss (the unit's IR is generated);
  - writes make their folder again if it went meanwhile (`cache::write_atomic`).

  `crates/driver/tests/cache.rs` (`entries_removed_mid_build_are_made_again`) removes each kind at the worst moment (debug builds read `RAIN_TEST_CACHE_VANISH`), and `trims_during_builds` races real trims of a cache made to look unused against `rain run`, `rain run --release`, `rain test` and `rain build`.
- **Removing.** A trim holds `trim.lock` (an advisory lock the system drops if the trim dies), checks each entry's time again just before removing it (an entry used since stays), renames it into `trash/` and then deletes it, so a reader sees an entry whole or not at all. `trash/` left by a trim that died is emptied by the next.
- **Only Rain's.** Only the folders and names in `cache::KINDS` (and the partial-write names) are ever removed.
- **Reproducible.** A trimmed cache gives the same binaries, byte for byte: `cached_builds_match_full_builds` (crates/driver/tests/native.rs) trims the kept cache's objects and libraries every other step.
- **Tests.** `.cargo/config.toml` points every `rain` that `cargo test` (and `cargo run`) starts at `target/tmp/rain-cache` (`force`, so a shell's RAIN_CACHE_DIR doesn't win), and compiletest run by hand defaults to the same; `cli.rs`'s `tests_never_use_the_shared_cache` checks it.

## Adding a kind of entry

One entry in `cache::KINDS`: its folder, a line for `rain cache`, the names of its entries (`{hex}`, `{n}`, `{name}`, `{any}`, a trailing `/` for a folder), its owner (`Shared`; `Compiler` for entries only the build that wrote them can use, which then go in `FOLDER/ID/` with `cache::identity()`; `Process` for a process's working folder) and whether automatic trims remove it. Its readers mark hits with `cache::hit` or `cache::used`, write with `cache::write_atomic`, and treat a missing entry as a miss.

## Cost

Measured 2026-11-03: last-used marks cost nothing measurable on warm builds and checks (under 1% when every hit marks); finding a trim due costs one `stat`, and starting one about as much as nothing measurable; the trim itself, in the background, scans 100,000 entries in 0.3 s and removes 50,000 in about 6 s.
