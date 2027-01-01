# Benchmarks

Each benchmark is a Rain program (`NAME.rn`) and the same program in Rust (`NAME.rs`). `run.py` builds both, Rust with `-C opt-level=3` and again with overflow checks on (Rain always checks, SPEC §4), checks that the outputs match, and prints median wall times.

```bash
python3 bench/run.py                       # all benchmarks, 5 runs each
python3 bench/run.py --filter fib --runs 9
python3 bench/run.py --save LABEL          # also writes results/DATE-LABEL.json
python3 bench/run.py --compare bench/results/2026-10-24-after-perf-pass.json
```

## Saved results

`results/` keeps runs to compare against. Each file records the date, commit, machine, rustc version and the times in seconds.

| File | What it is |
| --- | --- |
| `2026-10-24-before-perf-pass.json` | After M6, before any tuning (commit e9ea976) |
| `2026-10-24-after-perf-pass.json` | After the first performance pass |

Results on Apple M5, Rain after the pass versus Rust:

| benchmark | Rain before | Rain after | Rust | Rust with overflow checks |
| --- | --- | --- | --- | --- |
| arrays | 0.349s | 0.228s | 0.091s | 0.207s |
| dyn | 0.214s | 0.209s | 0.206s | 0.206s |
| fib | 0.422s | 0.247s | 0.143s | 0.235s |
| hash | 0.082s | 0.036s | 0.079s | 0.079s |
| loops | 0.123s | 0.115s | 0.110s | 0.167s |
| procs | 0.335s | 0.324s | 0.377s | 0.375s |
| strings | 0.680s | 0.285s | 0.306s | 0.310s |
| vec2 | 0.325s | 0.317s | 0.315s | 0.315s |

Times vary a few percent between runs; compare ratios on the same machine.

## Lazy iterators

`iter_hand`, `iter_eager` and `iter_lazy` do the same two jobs three ways, for the lazy-iterator design: the sum of `x * 2` over the multiples of 3 below 10 million, 20 times, and the sizes of the first 3 of 100,000 words that start with "w9", 200 times. `iter_hand` is the loops written by hand, `iter_eager` the eager `select`/`map` chains, `iter_lazy` std's lazy chains (`(0...n).each.select { ... }.map { ... }.sum { ... }`, and `words.each.select { ... }.map { ... }.first(3)`, lent, borrowing the words and `prefix`). Each Rust file does the same; Rust's lazy chains borrow too. `RAIN_ALLOC_STATS=1` on a Rain binary prints its allocations.

```bash
python3 bench/run.py --filter iter_
```

On Apple M5 (2026-11-07, load average 5-9), median of 7:

| benchmark | Rain | Rust | Rust with overflow checks | Rain allocations |
| --- | --- | --- | --- | --- |
| iter_hand | 0.100s | 0.100s | 0.100s | 200,218 |
| iter_eager | 0.267s | 0.222s | 0.237s | 2,428,458 |
| iter_lazy | 0.101s | 0.102s | 0.100s | 200,658 |

200,018 of each count is building the words. By job (best of 9, CPU time): the first takes 0.098 s by hand and lazily, 0.187 s eagerly; the second 0.003 s by hand and lazily, 0.073 s eagerly.

## StaticArray

`sha_static` and `sha_array` run 2,000,000 SHA-256 compressions (FIPS 180-4's message schedule of 64 words and 64 rounds) over a block that changes each time. `sha_static` keeps the state, the block and the schedule in `StaticArray(UInt32, 8/16/64)` and the round constants in a `StaticArray` constant; `sha_array` is the same code with `Array`s (a new schedule array and a cloned state per block). Each Rust file does the same with `[u32; N]` arrays or `Vec<u32>`s. Rotations are written as shifts by constants: a shift by a variable amount calls the runtime (`rain_int_shift`), which made both Rain versions about 10x slower than Rust.

On Apple M5 (2026-11-10, branch `static-array`), CPU time (user + system, best of 9; wall times were unusable with other agents' test suites running, load average 70 to 190):

| benchmark | Rain | Rust | Rust with overflow checks |
| --- | --- | --- | --- |
| sha_static | 0.299s | 0.294s | 0.294s |
| sha_array | 0.566s | 0.336s | 0.331s |

So Rain with `StaticArray` matches Rust's arrays (1.02x), and is 1.9x faster than the same Rain code with `Array`, which is 1.7x Rust's `Vec`s.

## Dev mode

`dev.py` runs the same programs in dev mode (`rain run`, the MIR interpreter) with their loop counts divided (by 100 unless `DIVIDE` says otherwise; `fib(40)` becomes `fib(31)`) and `dev/*.rn` (moves and struct fields). It reports the median CPU time of each. `--baseline BIN` runs another `rain` alternately, so both see the same load, checks their outputs match and prints the speedup.

```bash
python3 bench/dev.py                                  # target/release/rain
python3 bench/dev.py --baseline OLD/rain --save LABEL # also writes results/dev-DATE-LABEL.json
python3 bench/dev.py --compare bench/results/dev-2026-10-26-v1.json
```

| File | What it is |
| --- | --- |
| `dev-2026-10-26-v1.json` | The interpreter before the rewrite (tag `dev-mode-v1`) |
| `dev-2026-10-26-stage1.json` | Stage 1: decoded code, places found without allocating, reused frame storage |
| `dev-2026-10-26-stage2.json` | Stage 2: typed `Int64`/`Float64`/`Char` instructions, fused compare and branch, intrinsics reading operands in place |
| `dev-2026-10-26-stage3.json` | Stage 3: 32-byte values, structs and union payloads shared and copied on write, strings and arrays changed in place |
| `dev-2026-10-27-interpreter.json` | The interpreter on 2026-10-27, before native dev mode |
| `dev-2026-10-27-fast.json` | `--fast`: the same programs as dev-flavor native builds (mostly `rain run`'s own 15 ms at these sizes) |

## Dev-flavor native code

`dev.py --fast` runs each program with `rain run --fast` instead of interpreting it (after an untimed run that builds it). At those sizes `rain run`'s own work dominates, so `fast.py` compares the code itself: it builds each benchmark at full size with `rain build --fast` and plain `rain build`, checks the outputs match, and times the binaries. `--interp FILE` adds an estimate of the interpreter at full size from a `dev.py` result.

```bash
python3 bench/dev.py --fast --compare bench/results/dev-2026-10-27-interpreter.json
python3 bench/fast.py --interp bench/results/dev-2026-10-27-interpreter.json
```

On Apple M5:

| benchmark | release | fast | fast/release | interpreter (est.) | interpreter/fast |
| --- | --- | --- | --- | --- | --- |
| arrays | 0.233s | 0.233s | 1.0x | 61.4s | 263x |
| dyn | 0.211s | 0.282s | 1.3x | 68.0s | 241x |
| fib | 0.277s | 0.259s | 0.9x | 35.3s | 136x |
| hash | 0.035s | 0.060s | 1.7x | 8.1s | 135x |
| loops | 0.121s | 0.200s | 1.6x | 14.5s | 73x |
| procs | 0.332s | 0.339s | 1.0x | 15.7s | 46x |
| strings | 0.332s | 0.325s | 1.0x | 2.0s | 6x |
| vec2 | 0.321s | 0.841s | 2.6x | 256.5s | 305x |

## HTTP load test

`load.py` builds `http/server.rn` (the hit counter on port 8099, which stops after a fixed number of requests) natively, runs it with `RAIN_CHECK_LEAKS=1`, and drives it with ApacheBench (`ab`, part of macOS): 100,000 requests over keep-alive connections, then 20,000 with a new connection each. It fails if any request fails or the server exits non-zero (an allocation left unfreed).

```bash
python3 bench/load.py
```

On Apple M5 (2026-10-24, the server on one thread): about 165,000 requests per second over keep-alive and 45,000 with a new connection each, no failures, memory flat at about 2.5 MB, nothing left unfreed.

## Rain against Rust and Go

`langs/run.py` compares the three languages on three things (each part saves `results/langs-DATE-PART.json`):

```bash
python3 bench/langs/run.py cpu       # 13 CPU-heavy programs, 5 runs each in rotation
python3 bench/langs/run.py compile   # build after an edit, debug build, cold build; plus 2,000- and 20,000-line generated programs
python3 bench/langs/run.py dev       # the agent loop: check, run, test after an edit; rain dev start and swap; rain test --affected
python3 bench/langs/run.py http      # "Hello, World!" servers under a Go load generator, one core and all cores
python3 bench/langs/datasets.py DATE OUT   # the row files the results page charts
```

- **cpu:** n-body, spectral-norm, mandelbrot, fannkuch-redux and binary-trees from the Benchmarks Game (`langs/cpu/`), plus the eight programs above, each in Rain, Rust (plain and with overflow checks) and Go, single-threaded, checked to print identical output.
- **compile:** each build follows an edit (lines shifted, a statement added), so each language compiles the program again with its standard library cached as after first use.
- **dev:** the loop an agent repeats, each step after an edit, on the generated programs (with one test per function) and the Benchmarks Game programs at smaller sizes. It covers type-checking, running in each language's quick mode (`rain run`, interpreted and `--fast`; a debug `rustc` build; `go run`) and running the tests. It also covers Rain's own fast paths, which are what agents use: `rain dev` start-up and the time from saving a one-function edit to the swap (native and `--interp`), and `rain test --affected`. Rain's goal is a `rain dev` loop faster than Rust's rebuild-and-run, on par with Go's; release builds are for deploys.
- **http:** Rain's `Http::Server`, Go's `net/http` and Rust's hyper on tokio (`langs/http/`), 256 keep-alive connections from `langs/http/load`, which runs on the same machine.

On Apple M5 (2026-10-31, Rain at 7c56e5e, rustc 1.99.0, Go 1.27.1), geometric mean of time relative to plain Rust over the 13 programs: Rain 1.16×, Rust with overflow checks 1.15×, Go 1.29×. Rain matches checked Rust (1.01×) and is ahead of Go (0.90×). Its slowest are n-body (2.1×) and spectral-norm (1.6×), its best hash (0.43×). A 20,000-line program builds in 1.35 s (Rust 2.57 s, Go 0.24 s). The HTTP rows were rerun at 5342212, after the HTTP speedups, with other apps using 3–4 cores: on one core the servers answer 121,000 (Rain), 126,000 (Rust) and 93,000 (Go) requests a second, so Rain is at 97% of hyper. Peak memory under load is 10.6 MB (Rain), 6.4 MB (Rust) and 12.7 MB (Go). On Linux (a Lima VM on the same Mac, 6 vCPUs, epoll) one core gives 170,000 (Rain), 186,000 (Rust) and 86,000 (Go), Rain at 91%, with 9.8, 7.1 and 21.7 MB (`langs-2026-10-31-http-linux.json`). Rain's server uses one thread, so it doesn't gain from more cores yet.

Rerun late on 2026-10-31 with Rain at 40c466c (HTTP speedups, parallel scopes, security fixes), on macOS and in the Linux VM (`-linux` files; Go 1.26.8 there). The Mac was busy (load average about 7), so its times are about 45% above the morning's for every language; ratios held: CPU geometric mean vs Rust 1.18× (Rust with overflow checks 1.16×, Go 1.31×), 1.23× in the VM. HTTP on all cores, with Rain now on every core: macOS 160,700 (Rain), 162,200 (Rust), 154,700 (Go), capped by the load generator on the same machine; Linux 406,000 (Rain), 379,000 (Rust), 229,000 (Go). One core on Linux: 195,000 (Rain), 216,000 (Rust). The 20,000-line program's optimized build takes 2.02 s in Rain against 3.55 s in Rust on macOS, but 4.83 s against 2.86 s in the VM: Rain's build is slower on Linux, which needs looking into.

Rerun on 2026-11-01 after three speedup branches (`perf/float`, `perf/checks`, `perf/linux-build`, combined at 22dba7b), on macOS and in the Linux VM (`langs-2026-11-01-*`). Geometric mean of time relative to plain Rust: Rain 0.88× on macOS (was 1.18×) and 0.91× on Linux (was 1.23×), against 1.16×/1.18× for checked Rust and 1.31×/1.44× for Go; Rain was fastest on 6 of the 13 programs on macOS. n-body 2.20× → 1.01× (`-O3`, `noalias` parameters, private linkage so `advance` inlines into `main`), spectral-norm 1.65× → 1.07× (small checked functions inline again), arrays 3.13× → 1.19× (an overflow-safe vectorized path for summing loops, inline push), binary-trees 0.90× → 0.48× (drop helpers check inline), strings 1.10× → 0.67× on macOS and 1.85× → 1.05× on Linux (exact-size copies, one-pass split, the allocator's fast path inline; Rust gained on Linux from glibc's malloc, Rain uses its own pool). fib stays about 1.6–1.7× plain Rust and 1.07× checked Rust: plain Rust turns the second recursive call into a loop, which with checked additions would move where an overflow panics. The 20,000-line program builds in 1.89 s (Rust 3.83 s) on macOS and 2.37 s (Rust 2.78 s) on Linux, where it took 4.83 s before: builds start their heaviest units first, Linux links use lld when it's beside the C compiler, and the harness now alternates languages in every compile round (before, all of Rain's builds ran before Rust's while the Mac was busy, which accounted for much of the 4.83 s). HTTP is unchanged in ratio: one core 99% of hyper on macOS and 92% on Linux, all cores 373,000 against Rust's 357,000 on Linux (every server about 8% lower than the day before; Adobe apps kept about four Mac cores busy). The VM has no `libssl-dev`, so its runs set `LIBRARY_PATH` to a folder linking `libssl.so`/`libcrypto.so` to the `.so.3` files.

The dev loop (2026-10-31), medians of five, each after an edit, on the 20,000-line program. Rain's interpreter isn't measured: it is to be removed.

- **Edit to running code:** `rain dev` swaps the edit in after 0.16 s (0.10 s on 2,000 lines); `go run` takes 0.35 s, a Rust debug build and run 0.90 s. Each timed edit changes the function's length: since `rain dev` records panic positions relative to each function (docs/dev.md), the functions after it keep their code; before, they were compiled again (4.3 s at 20,000 lines). On this one 20,000-line file, re-reading and rechecking it is most of Rain's time.
- **Type-check:** `rain check` 0.09 s; `go build` 0.25 s, `rustc --emit=metadata` 0.31 s.
- **Tests:** `rain test --release` 1.8-2.8 s (a full native test build; there's no quick native test mode yet), `go test` 0.53 s, Rust 1.36 s.
- **Starting `rain dev`:** 0.42 s (a full dev build of the program).
- **CPU-heavy code in quick mode** (Benchmarks Game programs at smaller sizes): `rain run --fast` is level with `go run` and a Rust debug build.

Caveats:
- Go's float programs wrap products in `float64(...)` so Go can't fuse them into FMA instructions, keeping outputs identical to the other languages.
- In the HTTP all-cores round the load generator, not the servers, is the limit; `requests_per_cpu_s` stays comparable.
- Server memory is the peak physical footprint under load (`proc_pid_rusage` on macOS, `VmHWM` on Linux). Earlier runs read `ps` RSS at the end of the load, which on macOS leaves out compressed pages and came after Rain had freed its connection buffers, so Rain looked smaller than Rust.
- On Linux the results file ends in `-linux`.

## Deque

`deque` turns a queue over with `Deque` (grown to 1M and drained, then a worklist of 1,000 turned 20M times) against Rust's `VecDeque`; `deque_array` turns the same worklist 2M times with `Array#shift!` against `Vec::remove(0)`. `results/2026-11-10-deque.json` has a run.

## MySQL driver

`mysql/run.py` times the `mysql` drop against MySQL's own C client, on a server of its own (a Unix socket and a temporary data folder; Homebrew's service isn't touched). `mysql/bench.rn` and `mysql/bench.c` do the same work and must print the same checksum.

```bash
python3 bench/mysql/run.py --save bench/results/mysql-DATE-LABEL.json
python3 bench/mysql/run.py --driver new=PATH   # also a built bench program
```

Before and after the clean-room driver (`results/mysql-2026-12-26-before.json` and `-after.json`). Apple M5, MySQL 26.10.0, medians of 5; the C client's times are from the second run:

| task | Rain before | Rain now | C client |
| --- | --- | --- | --- |
| 300 logins | 0.014 s | 0.014 s | 0.014 s |
| 30,000 pings | 0.246 s | 0.247 s | 0.232 s |
| 30,000 selects by key | 0.375 s | 0.348 s | 0.344 s |
| 1,000,000 rows, text | 0.909 s | 0.337 s | 0.368 s |
| 1,000,000 rows, prepared | 1.094 s | 0.367 s | 0.261 s |
| 30,000 inserts | 0.368 s | 0.358 s | 0.346 s |
| 32 MiB there and back, 5 times | 1.684 s, 1,191 MB | 0.785 s, 279 MB | 0.584 s, 133 MB |

`mysql/attacks/attack.py PROBE` attacks the driver as a hostile server, after known vulnerabilities in other MySQL clients (BACKRONYM, Riddle, the `LOCAL INFILE` file reads, clear-text login switches, impostor RSA keys, unchecked lengths). `PROBE` is what `rain build bench/mysql/attacks/probe.rn -o PROBE` makes. On 2026-12-26 the earlier driver stopped 139 of 145 and the new one all 145.

## PostgreSQL driver

`python3 bench/postgres/run.py` times the `postgres` drop on a server of its own, with PostgreSQL's own `pgbench` and `psql` beside it where they do the same work (`results/postgres-2026-12-28.json`: Apple M5, PostgreSQL 19.0, medians of 5; the Mac was busy with other work).

| task | Rain | `pgbench` or `psql` |
| --- | --- | --- |
| 300 logins | 0.415 s, 5 MB | 0.599 s, 8 MB |
| 300 logins over TLS | 1.722 s, 9 MB |  |
| 30,000 pings | 0.254 s, 5 MB |  |
| 30,000 selects by key, prepared | 0.332 s, 5 MB | 0.390 s, 8 MB |
| 30,000 selects by key | 0.644 s, 5 MB | 0.630 s, 8 MB |
| 1,000,000 rows | 0.587 s, 5 MB | 0.193 s, 52 MB |
| 1,000,000 rows, passed over | 0.211 s, 5 MB |  |
| 30,000 inserts | 0.427 s, 5 MB | 0.356 s, 8 MB |

Reading many rows is where the driver is behind: `psql`'s time is only that of the query, not of printing it, and it holds the whole result in memory, but it's three times as fast. The driver checks every length and reads each value as it's asked for.

## CSV, URIs, forms, cookies and the HTTP client (`std/`)

`python3 bench/std/run.py` times 91 tasks against Go's standard library;
`run.py`'s first lines list its options. One program per language, `bench.rn`
and `go/bench.go`, does the same work and must print the same checksum. They
take turns, 5 runs each, and the table has the middle one. The client tasks
fetch from one Go server on 127.0.0.1. Rust isn't in it: its `csv`, `url` and
`cookie` crates would be a download.

Results: `results/std-2026-12-26.json` is Rain main 971061e099ee with the
earlier files, `results/std-2026-12-27.json` the files written new, and
`Array#concat!` copying whole arrays at once (it moved one element at a time,
which was most of `get_big` and `get_chunked`). What's left to Go, as the
authors' profiles have it:

- `cookies_read`, `cookie_write`: each part of a cookie is a string of its own.
- `uri_text`: seven parts are put after one another onto a string that grows
  on the way; `String` has no way to reserve room.
- `form_read`: `Hash` has no find-or-insert, so a new name is looked up twice,
  and gets an array of its own.
- `uri_parse`: a struct of eight parts, each a copy; Go's parts are slices of
  the text.

Eighteen of the tasks are for the parts written new on 2026-12-27 (JSON, logs,
options, UUIDs, the string scanner, `BitArray`, `Deque`, `Levenshtein`,
`Math.isqrt`): `results/std-parts-2026-12-27-before.json` has the earlier
files, `results/std-parts-2026-12-27-after.json` the new ones, with the old
program run beside them again (`before`). Go's standard library has no
counterpart for some. What's left:

- `options`: Go's `flag` keeps slices of the arguments, Rain copies them.
- `uuid_v4`: nearly all of it is macOS's `getentropy`, asked once per id.

Ten are for YAML and compression, written new the same day:
`results/std-yaml-compress-2026-12-27-before.json` and `-after.json`. Go's
standard library has no YAML. Seconds, on an M-series Mac with zlib 1.2.12:

| Task | Before | Now | Go |
| --- | --- | --- | --- |
| `yaml_parse` | 0.185 | 0.068 | |
| `yaml_write` | 0.263 | 0.035 | |
| `yaml_struct_read` | 0.243 | 0.090 | |
| `yaml_struct_write` | 0.350 | 0.033 | |
| `gzip_pack` | 0.167 | 0.120 | 0.061 |
| `gzip_unpack` | 0.280 | 0.033 | 0.155 |
| `gzip_small` | 0.117 | 0.061 | 0.380 |
| `gzip_stream` | 0.276 | 0.040 | 0.131 |
| `zip_write` | 0.219 | 0.090 | 0.065 |
| `zip_read` | 0.202 | 0.068 | 0.213 |

What's left to Go is `gzip_pack` and `zip_write`: nearly all of it is zlib's
own `deflate`. Go has a compressor of its own, whose
output differs.

Twenty-four are for big numbers, also written new that day:
`results/std-big-2026-12-27-before.json` and `-after.json`. Go's side is
`math/big`, which has no decimals.
Seconds, on the same Mac:

| Task | Before | Now | Go |
| --- | --- | --- | --- |
| `big_parse` | 0.260 | 0.031 | 0.102 |
| `big_parse_long` | 0.359 | 0.024 | 0.055 |
| `big_text` | 0.472 | 0.058 | 0.067 |
| `big_text_long` | 0.396 | 0.008 | 0.007 |
| `big_hex` | 0.417 | 0.020 | 0.048 |
| `big_small` | 0.163 | 0.097 | 0.115 |
| `big_add` | 0.348 | 0.178 | 0.175 |
| `big_mul` | 0.305 | 0.077 | 0.069 |
| `big_mul_mid` | 0.660 | 0.060 | 0.051 |
| `big_mul_long` | 0.455 | 0.010 | 0.008 |
| `big_div` | 0.444 | 0.131 | 0.138 |
| `big_div_long` | 0.311 | 0.026 | 0.021 |
| `big_modpow` | 0.509 | 0.162 | 0.157 |
| `big_gcd` | 0.495 | 0.009 | 0.011 |
| `big_factorial` | 0.406 | 0.005 | 0.014 |
| `big_pow` | 0.400 | 0.014 | 0.012 |
| `big_isqrt` | 0.540 | 0.024 | 0.102 |
| `big_pi` | 0.439 | 0.065 | 0.094 |
| `decimal_text` | 0.296 | 0.086 |  |
| `decimal_invoice` | 0.151 | 0.024 |  |
| `decimal_div` | 0.056 | 0.013 |  |
| `decimal_compare` | 0.115 | 0.019 |  |
| `rational_small` | 0.151 | 0.036 | 0.072 |
| `rational_sum` | 1.080 | 0.009 | 0.060 |

`big_parse` to `big_hex` read and write 1,000 digits, or 50,000 with `_long`;
`std/big_int/DESIGN.md` says which methods are used from which length. What's
left to Go is mostly multiplying, which text and division of long
numbers use too: Go has it in assembly, with the carry flag that Rain's
loops can't use.

Eight are for passwords, TLS and OAuth2, written new on 2026-12-27:
`results/std-secrets-2026-12-27-before.json` and `-after.json`. The TLS tasks
are a client and a server in one program, over OpenSSL in Rain and Go's own
TLS in Go. Seconds, on the same Mac:

| Task | Before | Now | Go |
| --- | --- | --- | --- |
| `bcrypt` | 0.321 | 0.313 |  |
| `pbkdf2` | 0.288 | 0.288 | 0.346 |
| `same_secret` | 0.866 | 0.127 | 0.066 |
| `tls_handshake` | 0.254 | 0.253 | 0.193 |
| `tls_bulk` | 0.262 | 0.252 | 0.151 |
| `tls_echo` | 0.183 | 0.171 | 0.151 |
| `oauth_url` | 0.167 | 0.227 |  |
| `oauth_token` | 0.290 | 0.319 |  |

`same_secret` compares two secrets without showing by its time where they
differ. `oauth_url` and `oauth_token` became slower: they check every address
and every field of an answer now, which they didn't.

Fifteen are for files, paths, times and processes, written new that night:
`results/std-system-2026-12-28.json`, with the program built before beside
it. Seconds, on the same Mac:

| Task | Before | Now | Go |
| --- | --- | --- | --- |
| `file_small` | 0.343 | 0.353 | 0.359 |
| `file_lines` | 0.292 | 0.094 | 0.107 |
| `file_gets` | 0.485 | 0.052 | 0.016 |
| `file_copy` | 0.552 | 0.239 | 0.427 |
| `dir_glob` | 0.503 | 0.317 | 0.155 |
| `path_text` | 0.329 | 0.276 |  |
| `glob_match` | 0.644 | 0.187 |  |
| `io_lines` | 0.380 | 0.069 | 0.022 |
| `time_parts` | 0.396 | 0.196 | 0.087 |
| `time_zone` | 0.535 | 0.074 | 0.121 |
| `time_wall` | 0.508 | 0.035 | 0.037 |
| `time_shift` | 0.465 | 0.166 |  |
| `zone_load` | 0.126 | 0.131 | 0.125 |
| `process_run` | 0.191 | 0.193 | 0.400 |
| `env_read` | 0.565 | 0.318 | 0.045 |

In `time_zone` the program from before gives other times: it ignored a zone's
rule for the years after its file's last change. What's left to Go:

- `file_gets`, `io_lines`: each line is a new string and an answer that may
  be an error; Go's scanner lends the same bytes again and again.
- `dir_glob`: the system is asked for each name whether it's a folder, since
  `Os.list_dir` doesn't say.
- `env_read`: Go keeps the variables in a map, Rain asks C's `getenv`, which
  goes through them all.
