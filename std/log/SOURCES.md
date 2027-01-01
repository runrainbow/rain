# Sources

No page on the web was opened, no other program's source was read, and the old `log` drop was never required, printed or searched for.

| What | What it was used for |
| --- | --- |
| `BRIEF2.md`, `log/PART.md`, `log/API.txt`, `log/given/` | What the drop does, its names, its speed today; `given/logging.rn` was run against the new drop |
| `shared2/SPEC.md`, sections 1 to 14 | The language. Section 3 says how a drop's main type works; section 14 has one paragraph about today's `log` (no global state, handles that work through a read-only borrow, the block forms), which says nothing `PART.md` doesn't |
| `shared2/docs/testing.md`, `manifest.md` | Doc examples, fuzz tests, a test's own clock, files and environment, capabilities |
| `shared2/prelude.txt` | `Time`, `File`, `StdStream`, `Env`, `Panic` |
| `shared2/std/alloc/{string,to_s,hash,shared,array}.rn` | What costs an allocation, what `String#inspect` escapes (so that `Value#inspect` can skip it for text it would leave alone), how a `Hash` compares and keeps its order |
| `shared2/std/os/{io,os}.rn` | How a stream writes a line |
| `shared2/std/core/{bool,int}.rn`, `std/os/time_format.rn` | Operators and signatures only |
| `shared2/std/uri/uri.rn`, `std/uri/test/security_test.rn`, `std/base64/test/fuzz_test.rn` | How std lays out comments and tests |

From general knowledge, not looked up: which characters end a line, start a terminal's command or turn text around (`PART.md` lists them), their UTF-8 bytes (the encoding is RFC 3629's), and what CWE-117, CVE-2021-42574 and CVE-2021-44228 are about.

Changed after it was delivered, 2026-12-27, by the session that ordered it: the fixes for two attack reviews (`DESIGN.md` marks the larger ones). That session had seen the ported files; the changes were written from the reviews' findings.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
