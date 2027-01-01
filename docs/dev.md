# `rain dev`

`rain dev [PATH]` runs a program and keeps it running while you edit it, swapping edited function bodies in. Messages go to stderr, prefixed `rain dev:` (`rain dev: building` when a build from scratch starts, which on a cold cache includes the standard library, and `rain dev: running` once the program runs); the program's output goes to stdout, a line at a time.

The program is a native dev build ([below](#native-dev-mode)) running as a child process, and each edit is compiled into a patch it loads. Snapshots need a program on one thread ([Snapshots](#snapshots)). Until 2026-11-01 `rain dev --interp` could run it in the MIR interpreter instead; tag `interpreter-final` keeps that code.

## What happens on a change

A watcher thread follows the project's files through the system's file notifications (inotify on Linux, FSEvents on macOS, by the `notify` crate), watching the folders that hold them: each loaded `.rn` file, each template a `template("...")` call reads, each folder holding a file an `embed` call matched (a file added or removed there changes what the pattern matches; contents aren't watched, since dev mode reads embedded files from disk when asked), and each `rain.yml`. On a notification it compares each file's modification time and size with what was read, so events for other files, or writes that changed nothing, do nothing; it also looks once a second in case a notification was missed. Where notifications can't be had (some network and container file systems), it polls every 100 ms. After a change it waits 10 ms for an editor to finish writing (50 ms when polling): a write still in progress is seen again by the event that follows. An edited template takes a full build. The program isn't interrupted: its new code is loaded while it runs. Then the project is checked again.

| The new code | What `rain dev` does |
| --- | --- |
| Has errors | Prints them; the old code keeps running |
| Has the same declarations | Swaps the new code in: `rain dev: swapped 1 function (main's block #1)` |
| Changes a declaration | Restarts: `rain dev: restarting: declarations changed (state is lost)` |

"Declarations" are what `rain check`'s cache fingerprints ([check-cache.md](check-cache.md)): every type, signature, field and constant, each file's requires, and each manifest. A one-line method's expression isn't part of its signature (until 2026-12-26 it was, so editing one restarted the program and made `rain test --affected` run every test).

A program that exits, or panics, runs again on the next change.

### Hearing about a swap

`Os.dev_swaps` counts the swaps of edited code that have finished: 0 when the program starts (again after a restart), always 0 outside `rain dev`. An edit with errors, one that changed no code (`no code changed`) and an eval's snippet don't count. `rain dev` keeps the count and sends `swaps N` to the runtime's command thread once the patch is in, waiting for its `ok` before printing `rain dev: swapped ...`. A rollback keeps today's count (the program is told again after the rollback's patches load). So a program that sees the count change is already running the new code, and so is anything that sees the message. A dev server can poll it to tell its browsers to reload (Reflect, the web framework in `../reflect-framework`, does). A blocking wait may come later.

### Hearing about errors

`Os.dev_diagnostics` is what the latest check printed, as the JSON `rain check --format=json` writes ([diagnostics.md](diagnostics.md#json-format-version-1)), on one line: an edit's errors (and warnings) while the old code keeps running, and an empty list once the code checks. A full build's report has every diagnostic; the fast path's has those of the bodies it checked again, so a warning elsewhere drops out until the next full build. Outside `rain dev`, and before the first report, it's a report with no diagnostics. `rain dev` sends `diagnostics LEN` and the bytes when the report changes (after starting the program, after each check, and after a rollback), before the swap's count. `GET /diagnostics` on the agent API answers the same report, also while the program doesn't compile. Reflect shows the errors over its pages and serves the report at `/_reflect/errors`.

## Rebuilds

An edit that changes text only inside bodies takes a fast path; anything else is a full build.

**The fast path.** A body is a method's (from the end of its first line to its `end`, or what follows the `=` of a one-line `def f(x) = x`), a test block's, or, in the entry file, a top-level statement. If an edited file's text outside its bodies is unchanged, in order:

- the edited files alone are read and parsed again (the watcher says which changed);
- the checker goes on from where the last check left it (`rain_hir::Session`): positions in the edited files move, and only the bodies whose text changed are checked again; declarations, types and every other body stay as they were;
- only the functions checked again, or moved, are lowered (`rain_mir::lower::lower_only`), plus code that inlines a changed generic or yielding body; every other function is a stub, for which the swap keeps the running code;
- the swap works from an index of the running program's names and callers, kept up to date, so it only looks at the new code.

If a private method whose return or block type is inferred now infers another one, the declarations did change after all, and a full build runs instead.

**Full builds** run to start or restart, and for edits outside bodies: declarations, requires, comments between definitions, `rain.yml`. Parsed files stay in memory, so only changed files are read and parsed again. They use `rain check`'s cache file: every body is checked (the session keeps them), but the ownership checker leaves out code lowered from bodies the cache says are unchanged and were clean, and the cache is saved for the next full build ([check-cache.md](check-cache.md#rain-dev)). If the declarations are the same (say a comment changed), the full build's code is swapped in; otherwise the program restarts.

Measured on a synthetic project of files with 20 small functions each (Apple M5, release build), from saving a one-line body edit to the swap:

| Files | Functions | Rebuild | Swap |
| --- | --- | --- | --- |
| 10 | about 360 | 2.1 ms | 0.7 ms |
| 100 | about 2,200 | 2.3 ms | 0.7 ms |
| 500 | about 11,000 | 2.0 ms | 0.4 ms |
| 2,000 | about 42,000 | 4.1 ms | 0.6 ms |

A full build of the 2,000-file project takes about 1.5 s. What's left that grows is small: building the checker's file list and one pass over the function table per edit.


Full builds read dependencies from their interface files where those are up to date (docs/interfaces.md). An edit to a file of a drop read from one always makes a full build, which reads that drop from source and checks again what the edit reaches; an interface change restarts the program as other declaration changes do, and is never patched over. `crates/driver/tests/cli.rs` (`dev_rebuilds_dependencies_read_from_interface_files`).

## How a swap works

`rain_mir::hotswap::merge` merges the newly lowered program into the one that's running (`rain dev` keeps its MIR):

- Functions are matched by name: the linker symbol, or for a proc's or spawned block's body, its parent's name and its place among the parent's procs and blocks (`Function::parent`). Structs, interfaces, vtables, C functions and constants are matched by name too; a proc's captures are named after the proc.
- A function whose body changed is appended under a new id; positions count, so a function that only moved is updated too and panic reports point at today's source. Only functions whose code changed are listed in the message.
- Every reference to a replaced function is redirected: calls in other functions, vtables (so a proc value made before the swap, such as an HTTP server's handler, runs the new body), `finalize` methods and constant initializers.
- A frame already running a function keeps its old body until it returns. `main` itself keeps running its old code.
- If a struct both programs have changed layout (for example a proc now captures something else, while a value of the old proc may exist), the swap fails and the program restarts.

Values never need converting: declarations are unchanged, so every type keeps its layout. Interface values hold vtable ids, and old vtables stay where they were.

## Native dev mode

What `rain dev` runs by default (`crates/driver/src/native_dev.rs`):

1. **Start.** The program is built as a dev build ([Native dev builds](#native-dev-builds)) into `$RAIN_CACHE_DIR/dev/PID/NAME`, and started with `RAIN_DEV_SOCKET` naming a Unix socket `rain dev` listens on, and with `RAIN_THREADS=1` unless `rain dev --threads N` asks for more (an inherited `RAIN_THREADS` doesn't count): parallel scopes, `spawn_detached` and `par_map` then run on the program's one thread, and snapshots work, an HTTP server's too. The runtime connects before running anything, starts a thread that waits for commands, and flushes output after each line.
2. **Edit.** The rebuild is the fast path or a full build ([Rebuilds](#rebuilds)), and `rain_mir::hotswap::merge` finds the functions whose code changed, as below. They become one patch unit (`codegen::Patch`): a function that replaces one the program has is compiled as `@"SYM.devN"`, and the patch's constructor stores it into `@"SYM.slot"`; a function new to the program (a new generic instance, a new proc) gets a trampoline, slot and body of its own, renamed `SYM.pN` if a proc's symbol repeats one the program has. Everything else the patch uses (other functions, constants, vtables, the runtime) is the program's.
3. **Load.** On macOS (arm64), `rain dev` links the patch's object itself (`crates/driver/src/macho.rs`) into memory the program reserved at its first patch (`region`: a `MAP_JIT` region for code and constants, and a writable one for data right after it): it resolves symbols against the patch, earlier patches, the program's symbol table (thread-local descriptors included) and, for the system's libraries, the program's `dlsym` (`sym`); applies the relocations LLVM uses for Rain code (pointers, calls, with a stub for any target out of branch range, page and page-offset addressing, GOT and thread-local loads, addends, subtractor pairs); takes a weak symbol (a shared vtable, whose address identifies its type) from the program; turns the patch's compact unwind entries into DWARF FDEs (with its LSDAs, loaded with its code) and has the program register them with the unwinder (`frame ADDR`, `__register_frame`), so a panic unwinds through patched code (SPEC §7); writes the bytes (`write`, `exec`) and calls the constructor (`call`). Elsewhere, or if the loader meets something it doesn't know (then for the rest of the session), the patch is linked into a shared object next to the program (macOS: a bundle, `-bundle -bundle_loader PROGRAM -undefined dynamic_lookup`; Linux: `-shared`, against the program's exported symbols) and `rain dev` sends `load PATH`; the runtime `dlopen`s it, which runs the constructor. On ELF the constructor's pointer goes straight into `.init_array` (`ir.rs`, `patch_constructor`): LLVM as inkwell sets it up puts `llvm.global_ctors` in `.ctors`, which glibc on aarch64 never runs, so before 2026-11-01 a Linux patch loaded but no slot moved to it. `RAIN_DEV_DLOPEN=1` makes macOS use `dlopen` too. Either way the runtime answers `ok` or `error REASON`, and calls that start from then on run the new code; frames already running finish the old. This holds while several threads run the program (a parallel scope, an `Http::Server`): the patch's code is written and the instruction cache cleared (`sys_icache_invalidate`) before the constructor stores each slot with release ordering, so a thread that loads a new slot finds its code in place; old bodies are never unmapped (the patch region and `dlopen`ed patches stay for the program's life), so a frame on any thread can finish its old body.
4. **End.** Ctrl-C reaches `rain dev` and the program (they share the terminal's process group): `rain dev` ends, and with it the program, even one that catches INT (`Signal.watch`), since its command thread exits when its socket closes. When the program exits or panics its socket closes; exit code 101 is a panic, whose report the program printed itself. A panic that ends only a fiber (SPEC §7) sends its report the same way and the program goes on; so does one a `call_catching` takes, whose `Panic#report` in the program has no source lines (only `rain dev` can render relative positions). A restart kills it and starts a new build. If `rain dev` goes away, the program's command thread sees the socket close and exits. Each `rain dev` keeps its builds in `$RAIN_CACHE_DIR/dev/PID/`, removed when it ends; at start it removes those of processes that are gone.

Measured with a release `rain` on an Apple M5 (the HTTP hit counter of `tests/cli.rs`, the standard library already cached): the program is running 255 ms after `rain dev` starts (the interpreter took 100 ms), and a swap takes about 10 ms: compiling the patch, then 0.1 ms to load it into memory (the first swap of a session takes about 50 ms while LLVM sets up). With `dlopen` it took about 140 ms, nearly all of it macOS checking each newly written library the first time any process loads it; on Linux `dlopen` and linking take under a millisecond each. The interpreter swapped in 0.2 ms. From saving a file to the swap (2026-10-31, `bench/langs/run.py dev`, each edit changing the function's length): about 20 ms for the notification and the 10 ms settle, plus the rebuild and patch, so about 50 ms on a 2,000-line file and about 90 ms on a 20,000-line one, where re-reading and rechecking the one large file takes most of it. Before panic sites were relative ([Panic positions](#panic-positions)), such an edit compiled every function after it again: 0.5 s at 2,000 lines, 4.3 s at 20,000.

## Native dev builds

`rain run`, `rain test` and `rain build --fast` build the dev flavor of the native backend (`codegen::Options::dev`), which `rain dev` runs and patches:

- **Lightly optimized.** LLVM's `default<O1>` passes with `-O1` code generation: a whole program builds as quickly as at `-O0`, and the code runs within 1-2.6 times of release (`bench/fast.py`). The cache key includes the pass list (`codegen::DEV_PASSES`).
- **Every function behind a slot.** `@f` is a small trampoline that loads `@"f.slot"` (an atomic load) and calls what it points at, first the body `@"f.body"`. Every call, vtable thunk, spawn thunk and constant initializer calls `@f`, so a patch that stores a new body in the slot redirects all of them, while a frame already running the old body finishes it. Bodies are reached only through slots, so inlining (of trampolines) never hides a swap. The trampoline is a plain call, not `musttail`, which LLVM can't always honor at these levels; it costs one stack frame per call.
- **Nothing copied, nothing dropped.** Units don't copy other units' small functions in for inlining, ELF objects have no per-symbol sections, and the link keeps every function and exports it (`-rdynamic` on Linux; Mach-O executables export theirs), since a patch may call code the program never used.

`rain run` and `rain test` build this flavor too (dev mode, SPEC §16), so every run-pass, dev-vs-release and test-modes test runs it, and the last two compare it with release builds.

### Panic positions

An edit that changes a function's length moves every function after it in the file. If their code held their positions, they'd all need compiling again (about 4 ms each: 4.3 s for a 20,000-line file). So the programs `rain dev` runs and patches, and `rain test`'s dev-build test binaries (`codegen::Options::relative_sites`; not `rain run`, `--release` or `--fast` builds), keep panic sites relative to their functions:

- **Each site record** (runtime/rain_rt.c, `RainSite`) holds its span counted from its function's start and its function's symbol as `key`, with no rendered location or source. A second location in the same file is relative too; one in another file, and any site in code copied in from another file, stays as it is (`key` NULL). Only the drops built from source get relative sites (the program's own, and a test build's `test/` drop): a library's objects (the standard library's, a dependency's) are shared with builds that don't use the option, and its files don't move.
- **A panic** with such a site anywhere on the stack writes its raw report (as `RAIN_PANIC_RAW` does, each frame's key added) to `rain dev` over its socket (`panic LEN`, then the bytes). `rain dev`'s reader for that socket renders it from the source as it is and each function's span now (`native_dev::PanicPositions`, `parse_raw_panic_at`), before it sees the program end, so the report comes before "the program panicked". An eval's panic and `/inspect`'s frames use the same spans. A test binary's server writes every raw report to its stderr anyway, and `rain test` renders it with the functions' spans of the build (`native_tests::Server`, `panic::function_spans`), so tests, assertions, doc tests, property and fuzz shrinking and `--format=json` report exactly what absolute sites did.
- **Parts:** these builds cut each file into parts of about 8 functions (docs/native.md, "Pipeline"), so an edit to one function compiles one small part again (about 60 ms for a 20,000-line file, against 175 ms with the parts other builds use).
- **A swap** compares functions with their positions made relative to their start (`hotswap::merge_indexed`): one that only moved keeps its code and takes its new positions. The fast path doesn't even lower a function that only moved: it's a stub with its new span (`lower_only_with_stubs`), and its procs and spawned blocks, which are lowered with it, move by the same amount. A generic or yielding function is still lowered when it moves, with its callers, since they carry copies of its code.
- **Not exact:** a frame still running a replaced function's old body when it panics is reported with the new body's start (its offsets are the old body's).

## Restarts

A restart ends the program (the child process) and closes every socket it had open, so a server can listen on the same port again.

### A new `rain`

`rain dev` keeps an eye on its own binary (the path `current_exe` gave when it started) along with the watched files, at the watcher's looks (at least once a second; every 100 ms in the port): when its modification time, size or inode differs from what it was at the start, and holds still for one more look (a binary the linker is still writing, or one that's gone mid-rebuild, doesn't count), `rain dev` stops the program as on a restart, prints `rain dev: the rain binary changed; restarting with the new one`, and replaces itself (`exec`) with the new binary, with the same arguments and environment, in the same process. So a `rain dev` (or a `reflect dev` running it) started before a `cargo build` doesn't go on checking edits with the old compiler. The cache is left as it is. If the new binary can't be started, it says so and goes on with the old one, building the program again. `rain dev --api` writes a new token file and port, since the new process starts its API afresh.

## Tests

`tests/cli.rs` runs `rain dev` on an HTTP hit counter: an edited handler takes effect without a restart and keeps the count, `Os.dev_swaps` counts the swaps (0 again after a restart), `Os.dev_diagnostics` holds an edit's errors while the old code answers, an edit with errors leaves the old code answering, and a new declaration restarts it (`dev_swaps_handler_bodies`). `dev_native_patches` swaps an abstract-class type test on values the old code made, a function that calls itself, a new generic instance and a later patch calling it, then checks a panic's report points at the edited line. Another test checks that a program that exited runs again (`dev_reruns_after_exit`), and one runs a copy of `rain`, renames a new copy over it, and checks that `rain dev` says so and runs the program again as the new binary (`dev_restarts_when_rain_is_rebuilt`). `dev_api`, `dev_native_api` and `dev_native_snapshots` cover the agent API: the token and browser checks, inspect, eval, and snapshots with the socket rules below.

## The agent API (`rain dev --api`)

JSON over HTTP on `127.0.0.1`, at a port the system picks. At start `rain dev` prints `rain dev: agent API on http://127.0.0.1:PORT (token in .rain/dev-api.json)` and writes `{"version": 1, "port": PORT, "token": "...", "pid": PID}` to `.rain/dev-api.json` next to the program (the drop's root, or a single file's folder), readable only by its owner. `pid` is `rain dev`'s own process. The file stays after `rain dev` is stopped, and its port is then free for anyone on the machine to listen on, so a client should check that `pid` is still running as its user before sending the token (`rain mcp` does; `kill -0 PID` in a shell).

`rain mcp` offers these requests to MCP clients as the `dev_inspect`, `dev_eval`, `dev_snapshot` and `dev_rollback` tools, finding the API through this file in the drop's folder ([mcp.md](mcp.md#the-running-program-the-dev_-tools)).

Every request sends `Authorization: Bearer <token>` (else 401). A request with an `Origin` header comes from a web page and is refused (403), so a page that guesses the port can't drive the program. Each request stops the program at its next safe point, is answered, and the program goes on.

| Request | Answer |
| --- | --- |
| `GET /inspect` | `{"version": 1, "state": "running" \| "exited" \| "panicked", "fibers": [{"id", "state", "frames": [{"id", "function", "at": {"file", "line", "col"}, "locals": {"name": {"type", "value"}}}]}]}`; frames outermost first |
| `POST /eval {"code": "...", "frame": ID}` | `{"value": "...", "type": "..."}`; `{"value": null}` if the last line has no value; `{"diagnostics": [...], "source": "..."}` (400) if it doesn't check; `{"panic": {...}}` if it panics |
| `POST /snapshot` | `{"id": "s1"}` |
| `POST /rollback {"id": "s1"}` | `{"ok": true}`, or 404 |
| `GET /diagnostics` | The latest check's report, as `rain check --format=json` writes it ([Hearing about errors](#hearing-about-errors)); answered while the program doesn't compile too |

Values are written like `@[Derive(Debug)]`'s `inspect`: `Cart(items: ["apple", "pear"], total: 42.5)`.

### Eval

The snippet is checked like code in a file of the main drop that requires every file of the drop and every drop it requires, so it sees all of the program's functions, types and constants. Its last line's value is the answer. It runs as a private function whose parameters are frame `frame`'s named locals, borrowed read-only like any parameter: the checker rejects changing or keeping them (`cart.items.push!("fig")` is E0307). Without `frame`, it sees only functions, types and constants. Under the hood:

```rain
private def rain_dev_see(x : T) forall T
end

private def rain_dev_eval(cart : Cart, n : Int64)
  # every line of the snippet but the last
  rain_dev_see(cart.items)
end
```

The new code is swapped in like an edit, then run on the stopped program, on a stack of its own (a panic reports only the snippet's frames). Errors point into that wrapper, which the answer includes as `source`. A snippet can't wait (sleep, a channel, a socket): the program is stopped, so waiting would never end.

If the files on disk have different declarations than the running code, eval answers 409 until the program restarts.

### How it works

With `--api`, `rain dev` builds the program for inspecting (`codegen::Options::inspect`); without it, nothing below is in the code:

- **Frame tables.** Each function keeps a table of its function id, each named local's address (`codegen::inspect_locals`) and the address of a byte per named local, in its fiber's call stack: the runtime keeps the stack's second half for them, `codegen::FRAME_TABLES` entries past each frame's site. Named locals live in memory and start zeroed; a local's byte is set when a statement assigns it as a whole (parameters at the start), and one not assigned yet is left out, as is a class or interface local that's moved out or not made yet. (An eval's snippet still gets every named local of the frame as a parameter, so it reads one not assigned yet as its zero value.)
- **Safe points.** Each function's start and each loop's end checks `rain_dev_pause`. `pause` sets it and waits (up to a second) until every thread has stopped at one, waits for something in the scheduler, or sits between fibers; a thread still in a system call leaves its fiber `running`, with no frames. `resume` lets them go.
- **Reading.** `fibers` lists each thread's unfinished fibers with their call stacks, and `read ADDR LEN` copies memory through a pipe, so a bad address is an error rather than a crash. `rain dev` writes values from what it reads (`crates/driver/src/native_inspect.rs`), with the backend's layouts (`codegen::layout`), written like `@[Derive(Debug)]`'s `inspect` (the rules the interpreter had). An interface value's vtable ends with its index in the program's vtables, which says what it holds.
- **Eval.** The snippet is checked as above and compiled into a patch with a C entry that reads each parameter from the frame's table. The runtime's command thread calls it while the program stays stopped (that thread never stops at safe points), on a call stack of its own. The entry sets the thread up as an `@[Export]` function's does, with a scheduler record and a fiber of its own: the program's thread has claimed the main scheduler at start, so an eval never takes over its poller (until 2026-11-10 the first eval did, and a snapshot after it failed on a program waiting in its poller). A snippet the same as an earlier one runs that one's code (the merge appends nothing for it), so it's found by its key, not as the last function added. `rain_dev_see` tells `rain dev` where its value is (`seen ADDR`) and answers reads until `done`. A panic in the snippet jumps back to the command thread (`siglongjmp`) with its report instead of ending the program. A frame from an earlier `/inspect` must still be running (404 otherwise: inspect again; a rollback starts a new process, so its frames are new too). If a patch fails to build or load, the program restarts.
- **Snapshots.** See [Snapshots](#snapshots).
- **Cost.** These builds run 2-6 times slower than plain `rain dev` (named locals stay in memory; measured on `bench/` programs).

### Snapshots

A snapshot copies the program's memory: fibers, frames, values, `Shared` cells, timers. Rollback puts it back and the program goes on from there, running the code as it is now (edits since the snapshot stay). Sockets and files aren't part of it (decided for M10): one closed since the snapshot stays closed, and using it fails as a closed one does (`Bad file descriptor`); ones opened since are closed, since nothing in the snapshot refers to them. Output already printed stays printed. A restart drops every snapshot.

On native code a snapshot is a copy of the stopped program made with `fork()` (runtime/rain_rt.c, "rain dev: snapshots"), so it costs little memory until the program changes its pages; measured on an M5, a snapshot takes about 6 ms and a rollback about 4.

- **One thread.** The program's own thread forks itself at its safe point, and a forked process keeps only that thread, so a program run with `--threads N` that has started other threads (a `spawn_detached`, `par_map` or parallel scope, which includes every `Http::Server`) gets 409; by default `rain dev` runs one thread, so this doesn't come up. So does one with a thread in a system call.
- **The copy waits.** It closes its files (keeping a note of their numbers and which files they were) so it doesn't hold sockets open the program closes, connects to `rain dev` and waits.
- **Rollback.** The copy forks again and the new process becomes the program; the copy waits on, so the same snapshot can be rolled back to again. The old program sends its open files to the new one over a Unix socket (`SCM_RIGHTS`) and ends. The new one keeps those the snapshot had, at their numbers, if each is still the same file (device and inode; on macOS, whose internet sockets have no inodes, the kernel's handle and generation count for a socket), so a socket closed since stays closed even if a new one got its number. Each number left is held by `/dev/null` and fails every operation until the program closes it. Signal watchers (`Signal.watch`) get new files at their numbers (a kqueue isn't inherited by `fork` and can't be passed over a socket) and their signals are caught again; the waiting copy gives them back their old actions meanwhile. It makes its own poller, waits again on the sockets its fibers were waiting on, connects to `rain dev`, and loads the patches made since the snapshot before going on.
- **After the program ends.** Rolling back to a snapshot of a program that exited or panicked runs it again from there (`rain dev: rolled back to s1; running`). Its files were all closed when it ended, so none come back.
