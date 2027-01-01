# Testing

Two kinds of testing: `rain test` for Rain programs, and the compiler's own suites under `tests/`.

## `rain test`

Tests are `test "name" do ... end` blocks at the top level of any file in a drop, next to the code they test (SPEC §16). They see what their file sees, including private helpers. `rain run` skips them.

```rain
def double(x : Int64) : Int64 = x * 2

test "doubles" do
  assert_eq(double(2), 4)
end
```

- `assert(cond)` panics unless `cond` is true; `assert_eq(actual, expected)` panics unless they're equal (with `==`) and shows both values.
- `rain test [PATH] [--filter TEXT] [--format=json] [--seed N] [--fuzz [SECONDS]] [--jobs N] [--release [--sanitize address]]` runs each test of the drop on its own, in a native test binary ([below](#how-tests-run)). A panic fails that test and the rest continue. Output from `puts` is captured and shown for failing tests; what a test prints to stderr is passed on when it ends. Exit code 1 if any test failed or the code doesn't compile. A `PATH` that's a file in a drop's `test/` folder runs that file's tests with the drop loaded as for the whole drop, so it sees the drop's namespace. A `PATH` that's a folder outside a drop's `src/` and `test/`, or in no drop, runs each `.rn` file with tests in it and the folders below as a program of its own, as `rain test FILE` does, and reports them together; hidden folders, folders named `corpus` and drops inside it are left out (a drop is named in a note). It's an error if none has tests.
- `--jobs N` runs up to N tests at once, each still in a process of its own; results, and what tests print to stderr, are reported in the tests' order, so the output is the same as one at a time. Without `--jobs`, the drop's `rain.yml` sets it (`test: jobs: N`, docs/manifest.md), else it's one per core. Tests that run at once must not share a file or a port: name them by `Os.pid`, or set `jobs: 1`. `--jobs 1` runs them one at a time.
- JSON: `{"version": 1, "tests": [{"name", "file", "line", "passed", "output", "panic", "fuzz_inputs"}], "diagnostics": [...], "summary": {"passed", "failed"}}`. `fuzz_inputs` is how many mutated inputs a fuzz test ran under `--fuzz` (`null` otherwise); human output shows it after the result. `panic` is a diagnostic object (see docs/diagnostics.md) or `null`; `diagnostics` holds compile errors, in which case no tests ran.

### Property tests and fuzzing

```rain
property "reversing twice changes nothing" do |a : Array(Int32), name : String?|
  a.reverse.reverse == a
end

fuzz "parsing never panics" do |data : Array(UInt8)|
  Json.parse(String.from_bytes(data))
  nil
end
```

- A `property` block runs 100 cases. Its inputs are generated: numbers, `Bool`, `Char`, `String`, arrays and hashes, nilable types, enums whose members carry no data, and structs whose fields (those without defaults) can all be generated, recursively (E0420 otherwise). The block passes when it ends in `true`; a block that only asserts may end in `nil` (E0421 otherwise).
- Inputs are drawn in Rain by `TestGen` (std/os/test_gen.rn) from a list of numbers `rain test` supplies (`Os.test_choices`); zeros draw the simplest values. Cases come from a seed, 0 unless `rain test --seed N`. A failing case is shrunk by making the list shorter and its numbers smaller while the property still fails, and the smallest inputs are printed (`n = 100`) above the panic.
- A `fuzz` block takes `data : Array(UInt8)`. Every `rain test` runs it on the empty input and on each file in `test/corpus/NAME/` (NAME is the test's name in lowercase with other characters as `_`; the folder is the drop's, or the one holding a single file or its `test/` folder). `rain test --fuzz [SECONDS]` (default 10) also runs mutated inputs (flipped bits, inserted, deleted and copied bytes, splices) for that long; an input that panics is shrunk and saved there, so later runs fail on it until it's fixed. There's no coverage guidance yet.

### How tests run

`rain test` builds the tests into one test binary (in the cache, linked from cached objects: the standard library's are compiled once) and runs them there. It's the dev flavor (`--fast`, what `rain dev` runs), and with `--release` the optimized one, with the same cases, shrinking and reports: the Rust runner draws each case from the seed, shrinks, mutates and keeps the corpus, and the binary only runs cases. The binary is built only when a test runs (not when `--affected` or `--filter` leaves none). `--release --sanitize address` builds it with AddressSanitizer, which finds memory errors in `unsafe` code and C calls; with `RAIN_CHECK_LEAKS=1` a case that leaks fails too. (Until 2026-11-01 plain `rain test` ran each case in the MIR interpreter; tag `interpreter-final`.)

After an edit, little is built again: the dev build's panic sites count from their functions' starts (docs/dev.md, "Panic positions"), so a function that only moved keeps its object, and `rain test` renders each report from the source; files are cut into parts of about 8 functions, so an edit compiles its function's part; the binary has no `main` (it never runs it), so top-level statements don't count; a link that would be the same is skipped; and clean bodies are loaded from a check cache of `rain test`'s own (docs/check-cache.md). `RAIN_TIMINGS=1` prints each step, running the tests included.

How the binary runs cases (runtime/rain_rt.c, `test_server`; crates/driver/src/native_tests.rs): started with `RAIN_TEST_SERVER=1`, it reads one command per line on stdin and runs each in a forked child, so each starts from a clean process. The child for the next command is forked while a case runs and waits on a pipe for its command (a fork costs about as much as a small case on macOS); cases still run one at a time, each child gone before the next starts. `--jobs N` starts N servers.

- `INDEX COUNT CHOICE...` runs test INDEX (its place in the program's test list, then the `describe` functions of properties) once with those choices. Plain tests and every report use this.
- `batch INDEX K`, then K lines of `COUNT CHOICE...`, runs them in turn in one child: a property's 100 cases, and fuzz inputs 128 at a time. A case that fails in a batch is run again on its own before it counts.
- `worker INDEX` starts a child that reads `COUNT CHOICE...` lines itself and runs each as it comes, until `end`: shrinking, which picks each input from the last result. The smallest input found is run again on its own for the report.

After each command the server writes `\x1erain-case-end STATUS` on stdout and `\x1erain-case-end` on stderr; batch and worker children write `\x1erain-batch-ok` on both after each input that passes. A case that ends without a Rain panic report (a signal, a sanitizer report, a leak) fails with R0113 and shows what it printed to stderr. Inputs of one batch or worker share a process, so they share constants and fibers left running; Rain has no mutable global state, so that can't change a result, and every reported failure comes from a clean run.

A doc example's `# => value` compares the value's `inspect` text; a type with neither `inspect` nor `to_s` fails the example (add `@[Derive(Debug)]`). (The interpreter rendered such values itself.)

# Compiler test suites

`tests/` holds seven suites, run by `tools/compiletest` (via `cargo test`, or directly). Each test is a `.rn` file; subdirectories are allowed. Directories named `auxiliary` hold helper files that other tests require and are not tests themselves. Tests run with `tests/` as the working directory, so paths in output look like `run-pass/hello.rn`.

Separately, a test in `crates/syntax/tests/corpus.rs` checks that every `.rn` file under `tests/` either has an expected syntax error or parses and formats to a stable result.

```bash
cargo test -p rain_driver --test suites               # all suites
RAIN_TEST_FILTER=moves cargo test -p rain_driver --test suites
cargo build && target/debug/compiletest tests --filter moves --json
```

A test in `crates/driver/tests` works in a folder of its own under `target/tmp` (`tests/tmp/mod.rs`, `tmp::fresh`). It's deleted when the test passes and left there when it fails, until that test runs again. `RAIN_KEEP_TEST_FILES=1 cargo test …` keeps them all. The tests' cache (`target/tmp/rain-cache`) is trimmed to 2 GB when the suites start, least recently used first; nothing used in the last two hours goes, so a run never loses what it just built.

## syntax

`rain fmt --check NAME.rn` must exit 0: the file parses and is already in `rain fmt` style. Use it for programs that exercise the grammar before they can run.

## fmt

`rain fmt --stdout NAME.rn` must print exactly `NAME.expected`, and formatting `NAME.expected` again must not change it.

## check-pass

`rain check --format=json NAME.rn` must exit 0 and report no diagnostics at all, warnings included. Until programs run (M3), this is where valid programs live; afterwards every run-pass test is checked the same way.

## run-pass

`rain run NAME.rn` (a native dev build) must exit 0 and print exactly `NAME.stdout` (empty output if the file is absent). If `NAME.stderr` exists, stderr must match it too. `compiletest --release` also runs each test with `rain run --release` and checks the same expectations; `--sanitize` builds those runs with AddressSanitizer and fails on leaks (LeakSanitizer and `RAIN_CHECK_LEAKS`). `cargo test` does both.

`compiletest --target T` (such as `x86_64-pc-windows-gnu`) runs only this suite, each test as a program for that target (`rain run --release --target T`), with the same expectations. A test the target can't run is `skipped`: every error is E0910, or it's listed in `tests/windows-skip.txt` with the reason. See docs/native.md, "Windows".

## compile-fail

`rain check --format=json NAME.rn` must exit 1 (0 when every annotation is a warning, for lint tests) and report exactly the annotated diagnostics, compared by file, code and line. A diagnostic in a helper file (one the test requires, usually under `auxiliary/`) is matched against annotations in that helper file. A line may carry several annotations (`# error[E0201] # error[E0201]`).

```rain
x = list            # error[E0301]: use of moved value
x = "a" +
  1                 # error[E0402]
puts(very_long_call(argument_one, argument_two))
# ^error[E0401]     each ^ moves the target one line up
```

- `# error[CODE]` and `# warning[CODE]`; text after `]` is for readers and isn't checked.
- Every reported diagnostic must be annotated, warnings included, and every annotation must be reported.
- A compile-fail file needs at least one annotation.
- If `NAME.stderr` exists, the human output of `rain check NAME.rn` (its stderr) must match it exactly too. Use it where a message's full text matters (notes, helps, examples), not only its code and line.

## dev-vs-release

`rain run NAME.rn` (the dev flavor) and `rain run --release NAME.rn` must give the same stdout, stderr and exit code, so panic reports must match too. If `NAME.stdout` or `NAME.stderr` exists, dev mode's output must also match it. (Until 2026-11-01 the dev side was the interpreter, and a third run compared `rain run --fast`.) Use this suite for programs aimed at differences between the backends (arithmetic edge cases, float formatting, drops, panics inside `finalize`).

## test-modes

`rain test NAME.rn` (the dev flavor) and `rain test --release NAME.rn` must give the same stdout, stderr and exit code (`# exit-code: 1` when some tests fail on purpose), and match `NAME.stdout` if it exists. Use it for plain tests, properties with shrinking, fuzz tests with saved inputs (`test-modes/test/corpus/`) and tests that use fibers. Under `compiletest --sanitize` the release run uses AddressSanitizer and the leak checks.

## Directives

Comment lines at the very top of a test file may set:

- `# exit-code: N`: expected exit code for run-pass and dev-vs-release (default 0), e.g. `101` for a panic test.
- `# timeout: SECONDS`: per-command timeout (default 20; three times as long with `--sanitize`, since AddressSanitizer builds and runs slower).
- `# env: NAME=VALUE`: an environment variable for every command the test runs, e.g. `RAIN_THREADS=1` for a parallel scope that must run on one thread; one line per variable.

## Output

Human output lists each test as `ok` or `FAILED`, then details for each failure, then a summary. `--json` prints `{"version":1,"tests":[{"suite","path","passed","skipped","message","millis"}]}`. Tests are reported in path order whatever order they ran in.

# Fuzzing

`fuzz/` has two `cargo-fuzz` targets, built with the nightly toolchain (`rustup toolchain install nightly`, `cargo +nightly install cargo-fuzz`):

- `parse`: lexer, parser, naming checks and formatter on arbitrary input; formatting a file that parses must be stable.
- `check`: type checking, lowering and the ownership checker on input that parses.

```bash
cd fuzz
cargo +nightly fuzz run parse corpus/parse -- -max_total_time=120
cargo +nightly fuzz run check corpus/check -- -max_total_time=120
```

Seed the corpus from the test suites first (`fuzz/corpus` is ignored by git):

```bash
mkdir -p fuzz/corpus/parse fuzz/corpus/check
find tests -name '*.rn' | while read f; do h=$(shasum "$f" | cut -c1-16); cp "$f" fuzz/corpus/parse/$h; cp "$f" fuzz/corpus/check/$h; done
```

A crash becomes a regression test in `tests/` before it's fixed.

## Doc tests

`rain test` also runs the examples in doc comments (SPEC §16, decided for M10). Each ` ```rain ` block in a `#` comment above a public declaration of the main drop is a test named `doc: NAME (FILE:LINE)`:

In a library drop (entry file `src/NAME.rn`), `rain check` warns (L0004) about each public method, type or enum whose doc comment has no example; a type reopened in several files needs one example. Programs are exempt, and a drop turns the lint off with `doc_examples: false` in its `rain.yml` (docs/manifest.md). The standard library is held to the same rule: `rain test --std-docs NAME` fails while any of its public declarations lacks an example.

```rain
# Doubles a number.
#
# ```rain
# double(2) # => 4
# xs = [double(1), double(5)]
# xs # => [2, 10]
# ```
def double(n : Int64) : Int64
  n * 2
end
```

Lines run in order. `expr # => value` checks that `expr`, written like `inspect` (`[2, 10]`, `"text"`, `Point(x: 1, y: 2)`, `nil`), is exactly `value`; a mismatch fails with `doc example: expected `[2, 11]`, got `[2, 10]``, pointing at the comment line. The examples are built as a file that sees the whole drop (every file and every required drop), so they can use anything the drop has; type errors in them point at the comment too. Private declarations' comments aren't run.

## Affected tests

`rain test --affected` runs only the tests that are new, failed last time, or reach code that changed since the last `rain test`. After every run, each test's record holds a hash of what it can reach: the text of every function it can call, directly or not (a call through an interface or an abstract method counts every method of that name), the constants they read, and the program's declarations. Records live in `$RAIN_CACHE_DIR/test/<hash of the project's path>.json`. The summary counts the rest as `skipped` (`N not affected`).

## Cached tests

`rain test --cached` skips each test whose inputs haven't changed since it last passed, with the same compiler build and flags, and reports it as passed and cached: `test src/calc.rn:3 doubles ... ok (cached)`, and `6 tests: 6 passed (5 cached), 0 failed`. With `--format=json`, each test has `"cached"` and `"cache"` (`hit`, `miss`, `fuzz`, or `outside world: time`), and the summary `"cached"`; a cached test's `output` is what it printed when it ran. rain.yml's `test: cached: true` makes it the default (`--no-cache` runs everything); without either, `rain test` is as before and writes nothing. Results are kept in the drop's definition index (docs/index.md, `test_results` and `test_inputs`).

**A test's inputs** are everything it can reach: what each function names after name resolution (calls, types, constants, its parameters' defaults); for a call that dispatches at run time (an abstract method, or a method of an abstract class), every instance method of that name and arity on a type whose values the test can have, that is, a type its code (or a class method it calls) names, with that type's parents; and, for each of the project's types reached, its methods the compiler calls without their being written (`to_s` for interpolation, `==`, `hash`, `clone`, `finalize`, `each`, ...). The standard library is followed through its calls, to the user methods it calls back and its primitives. The project's own definitions count by their text and signature, its types by their declarations (fields, defaults, parent, includes), its constants by their text and type; another drop by its source hash; the standard library by the compiler build. The drops' manifests, templates and embedded files count too. The key is the test and its flags: dev or release, the sanitizer, the panic mode, the target, and for a property test its seed (`--seed`, default 0).

**Never cached:** a test that failed (it runs again, so its report is current); fuzz tests (they run for a time and keep a corpus); and a test that can reach the world outside the program, unless the drop says so with `test: cache_outside: [...]`. That's known from the standard library's primitives each test reaches: real files (`fs.read`, `fs.write`; only for a test on the real files, below; reading or writing a file or pipe that's already open doesn't count, opening it does), the network (`net`: connecting, listening, accepting, looking up names), the real environment (`env`), processes (`exec`), C code of the project's own `lib` blocks (`ffi`, but not a `fun` its drop marks `@[NoOutside]`, which `rain audit` lists; the standard library's own C calls count as their capability, `tls` as `net`), the real wall clock or the monotonic one (`time`), real randomness (`random`), and the process's surroundings: its id, arguments, host name, CPU count and standard input (`process`). Writing to standard output or error doesn't count. The summary says how many tests always run for this (`1 test reaches the world outside the program (time) and always run`), and `RAIN_TIMINGS=1` prints how each one reaches it (`timer reaches time: calc|test "timer" -> calc|elapsed/0 -> core|Time.monotonic/0 -> core|Os.clock_mono/0`).

**The world a test sees.** Each test runs in a process of its own, which sees a world of its own unless it asks for the real one, so the same code gives the same result on every run and its result can be cached:

| What | In a test | The real one |
| --- | --- | --- |
| Wall clock (`Time.utc`, `Time.local`, `Os.clock_real`) | Starts at 2027-01-01 00:00:00 UTC and moves 1 microsecond at each reading, by each `sleep` and by `Time.advance_test_clock(1.hour)` | `Time.use_real_clock` |
| Local time zone | UTC, unless the test sets `TZ` in its environment | `Time.use_real_clock` |
| Random bytes (`Random.secure_bytes`, `secure_hex`, UUIDs, keys) | From a fixed seed, the same sequence in every test | `Random.use_real_source` |
| Environment (`ENV`, `Path.home`, `Dir.tempdir`'s `TMPDIR`) | Starts empty; holds what the test sets | `ENV.use_real` (drops what the test set) |
| Files (`File`, `Dir`, `Path#expand`'s working directory, `FileUtils`) | In memory: its repository's folder to read, an empty `/tmp`, `/dev/null` and the working directory; what the test writes stays in memory | `File.use_real` (what it made in memory stays out of sight) |

A test calls the `use_real` methods (or a helper it calls does), and from then on that process sees the real one; a test that can reach one of them counts as reaching `time`, `random` or `env`, so it always runs, and `rain audit` lists it (`test "NAME" at FILE:L:C uses the real clock instead of the test's own`). `Time.advance_test_clock(by)` moves a test's own clock forward, for expiry and rate-limit tests that shouldn't wait. Only programs `rain test` builds have any of this: the runtime is compiled apart for them, so a program `rain build`, `rain run` or `rain dev` makes has no test clock, seed or environment, nothing can turn them on, the `use_real` methods do nothing and `Time.advance_test_clock` panics. The monotonic clock (`Time.monotonic`) is always real, since the scheduler's deadlines and socket timeouts are on it, and programs a test runs (`Process.run`) get the real environment. Seeded random bytes aren't secure: they're for tests only, and a program never sees them outside `rain test`. `File.tempname` mixes the monotonic clock and the process id into its name on real files, so a test's seeded bytes can't repeat a name another run left behind; on a test's own files, which start empty, it doesn't, and its names are the same on every run.

**A test's files.** In memory, made afresh for each test:

- **What's there:** `/`; an empty `/tmp` (`Dir.tempdir`, since `TMPDIR` isn't set in a test's environment); `/dev/null`; the working directory `rain test` ran in, by the same path; empty folders at the real `TMPDIR` and `HOME`, for a test that calls `ENV.use_real`; and its repository's folder (the nearest folder above the drop with a `.git`; without one below the home folder, as in a repository downloaded as a ZIP, the outermost folder above the drop with a `rain.yml`, or the drop's own; a single file's for `rain test FILE.rn`), whose real files and folders the test reads, so fixtures beside the drop (`../fixtures/`) work too: each is looked up on disk the first time the test reaches it, and from then on lives in memory, so writing, deleting or renaming one changes only the test's copy, never the repository. Nothing else of the disk is there: `/etc/hosts` doesn't exist. Doc examples of the standard library (`--std-docs`) have no repository's folder.
- **How it behaves:** as the real files do, for the owner of every file: the same error numbers (`not_found?`, `IoError` messages), permission bits checked (`chmod 0o444` makes a file unwritable), the process's umask on new files, symlinks (40 at most in a path), hard links, `flock` between descriptors, seeking past the end, appending. Times come from the test's clock, so comparing a file's `mtime` with `Time.utc` works without `Time.use_real_clock`; real files keep their times. Descriptors are numbers from 2^30 up.
- **Cached:** a test on its own files reaches nothing outside through them, so it can be cached without `cache_outside: [fs.read]`. The real paths it read from its repository's folder count as its inputs: `rain test` hashes each (a file's contents, a folder's entries, or that it's missing) when the test passes, and runs it again when one changes.
- **What can't see them**, so a test that can reach it has the real files from its start (as if it called `File.use_real` first), counts `fs.read` and `fs.write` as before, and keeps working as it did: running programs (`exec`: `Process.run`, `system`), C code of the project's own `lib` blocks (`ffi`, but not a `fun` marked `@[NoOutside]`), such as SQLite opening a database file, and Unix sockets (a path on the real disk). That's decided from what the test can reach, as the cache works it out; a test that runs a program on its in-memory files anyway (through a call the reach misses) panics, rather than mixing the two. `Time::Location.load` reads the system's zone files, and `Os.executable_path` is the real binary's path. Calling `File.use_real` partway through a test leaves what it made in memory out of sight; open files keep working.

What isn't caught: a test whose result depends on something its code doesn't reach through these, such as timing between threads, or hash values (`Hash` and `String#hash` mix in a key chosen per process). A test like that can pass once and be cached; `--no-cache` runs it.
