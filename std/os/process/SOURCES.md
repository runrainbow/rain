# Sources

Written 2026-12-27 by a Claude agent (Claude Opus 5.6), from `BRIEF6.md`, `PART.md`, `API.txt` and `given/`.

## Web pages

None was opened.

## From memory, not opened

- POSIX: `kill` (0, -1 and negative ids are groups or everyone; EPERM means the process is there), `waitpid` (a child's id is kept until its status is taken), the environment as `NAME=value` strings, 128 plus the signal's number as a shell's status.
- RFC 3629: which bytes begin a character, how long it is, and which second bytes E0, ED, F0 and F4 rule out.
- That a closed descriptor's number is given out again, and that counting who uses it is how that's made safe: folklore. The three bits and their rules were worked out here.
- The traps `PART.md` names (ids cut to 32 bits, a `=` in a name, `PATH` with relative folders, CVE-2025-47906 by its number only). No patch was read.

## Files in `../shared6`

- `SPEC.md`: chapters 1 to 9 and 12, parts of 3, 14 and 16 (its paragraphs on processes and signals describe behaviour, not code).
- `docs/testing.md`, `docs/manifest.md` (its first half), the compiler's `--help`.
- `prelude.txt`: `Io`, `File`, `IoError`, `Duration`, and the signatures of `Process`, `Signal`, `Env` and `System`, which are those of `API.txt`. It shows that the old `Process::Pipe` held a `Shared(PipeState)`; that name isn't used here.
- `std/os/os.rn` (all of it), `std/os/fiber.rn`, `std/os/channel.rn` (`Lock`, and that a short section takes it), `std/os/io.rn`, `std/os/net.rn` (`Net`'s comments, and how streams wait), `std/core/atomic.rn`, `std/alloc/shared.rn`, the lists of methods in `std/alloc/string.rn` and `std/alloc/array.rn`.
- `std/alloc/deque/DESIGN.md` and `SOURCES.md`, for what these two files should hold.

## Tried

What the runtime's calls do was found by calling them: that nothing wakes a fiber waiting on a closed descriptor, what they answer for an empty command, NUL and `=` in a variable's name, too many watchers, too many open files, an ignored SIGCHLD, and odd entries in the environment a program starts with (from `python3`, through `execve`). `ps`, `sh`, `cat`, `printf`, `head` and `sleep` are what the tests run.

## Not seen

Nothing the brief forbids: neither the old files nor Crystal's, no other library's source, no excerpt of an old file in a panic or an error. The old `Process`, `Signal`, `Env` and `System` were not called, but for the numbers `Signal::USR1` and `USR2` in a first trial; `Io::Memory#unread` and `read_bytes(-1)` were tried once to see what other streams do.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
