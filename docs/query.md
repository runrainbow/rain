# `rain query` and `rain fix`

## `rain query`

Answers questions about a checked program, so an agent learns what it needs without reading whole files (SPEC §16). Every subcommand takes `--format=json`; human output is the default. A query needs a program that checks; otherwise it prints the errors and exits 1.

| Command | Answer |
| --- | --- |
| `rain query signatures [PATH]` | The public declarations of the drop, or of one file in it: what `rain doc --brief` prints, filtered by file, with what each function touches (below) |
| `rain query touches NAME [--path P]` | What the function or method `NAME` touches (`fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`), and for each capability the calls that lead from it to the code that uses it (below) |
| `rain query type FILE:LINE:COL` | The type of the innermost expression there, and what it is (`call to `Cart#total``, `local `cart``) |
| `rain query refs NAME [--path P]` | Where `NAME` is used in the project's own code (the standard library is left out), and where it's defined |
| `rain query affected [PATH]` | What changed since the last `rain check`: functions whose text differs or that are new, their callers (directly or not), and the tests that reach them; plus whether declarations changed |
| `rain query expand TYPE [--path P]` | The methods the type's `@[Derive(...)]` writes, as Rain source |
| `rain query definitions [PATH] [--from-index]` | Every top-level and type-level definition of the drop, or of one file in it, from the definition index ([index.md](index.md)): key, name, kind, file, span, doc comment, its five hashes (comments don't count in any but `text_hash`) and what it names. `--format=json` is the versioned listing other tools read (index.md, "The listing"), with the files it was made from and each one's text hash, so a reader can tell whether it matches the files it has. `--from-index` answers without checking first (instant, as the last clean check left it; its `files` are that check's) |
| `rain query dependents NAME [--all]` | The definitions that name `NAME` (a call, a type used, a constant read), from the index; `--all` follows them up (with each one's `depth`). `NAME` may be another drop's (`String#size`, `core\|String#size/0`) |
| `rain query callers NAME [--all]` | The same for calls only: the functions, methods, constants and tests that call the function or method `NAME` |
| `rain query changed OLD [NEW]` | Definitions added, removed, renamed (same kind and body under another key; `signature_changed` says if the header changed too) and changed between two listings or index snapshots (`.json` or `.db`), or between `OLD` and the drop as it is now. Changed ones say whether the body, the signature, or only something they name (`dependencies_changed`, by definition hash) changed |
| `rain query snapshot FILE` | Writes a copy of the index (after checking) to compare with later; `--format=json` prints `{"version": 1, "wrote": FILE}` |
| `rain query requirements OLD [NEW] [--check]` | Which tests, properties, fuzz blocks and doc examples a change removed or weakened, between two copies of a drop, read without checking ([requirements.md](requirements.md)); `--check` exits 1 when any was |
| `rain query show KEY [--path P]` | One definition's text, from its doc comment to its `end`, and the hash `rain edit --expect` compares ([edit.md](edit.md)). It reads the files without checking (split as `rain merge` splits them), so it answers while the code doesn't check or parse |
| `rain query embeds [PATH]` | Each `embed` and `embed_text` call (SPEC §11), by file, with the files it matched: each one's key, its id in the program and its size. It only loads the project, so it answers even when the code doesn't check |

`NAME` for `refs` is `name` (a top-level function), `Type#method` (an instance method), `Type.method` (a class method), a constant, or a type (whose class methods, `new` included, count as uses).

## What functions touch

*Since 2026-12-24.* Rain doesn't ask a signature to say what a function touches. The compiler already works out which capabilities each drop's code uses, for E0901 and `rain audit` (SPEC §12); the same facts, per function, are shown by the tools:

```
$ rain query signatures src/weather.rn
# a function with no `# touches:` line touches no capability (fs.read, fs.write, net, env, exec, ffi); `rain query touches NAME` shows the calls that do
struct Weather
  getter city : String
  def self.new(city : String) : Weather
  def self.fetch(city : String) : Int64
    # touches: net
  def self.cached(city : String) : String
    # touches: fs.read
  def self.refresh(city : String) : Int64
    # touches: fs.read, fs.write, net
  def label : String
end

$ rain query touches Weather.refresh
Weather.refresh touches fs.read, fs.write, net

fs.read   src/weather.rn:28:11    Weather.cached(city)
            src/weather.rn:17:14  File.read("cache/#{city}")         (std/os)
fs.write  src/weather.rn:30:5     Weather.save(city, old)
            src/weather.rn:24:9   File.write("cache/#{city}", text)  (std/os)
net       src/weather.rn:29:9     Weather.fetch(city)
            src/weather.rn:9:9    TcpListener.bind("127.0.0.1", 0)   (std/os)
```

What a function touches is worked out per function (`crates/driver/src/touches.rs`):

- **Its own code:** the capabilities E0901 counts for it (its body, its procs' and spawned blocks', and the standard library code it calls, as lowered for the types it uses: `File.write` touches `fs.read` and `fs.write`, since it opens the file, but not `exec`, though `Io`'s `print` can reach a process's pipe).
- **What it calls,** transitively, in any drop: a function it names (calls, yields to, passes as a value), through generic code (one function for all its instances), from the check cache's records of what each body names. A dependency's code counts here, although `rain audit` lists it under that dependency.
- **Dynamic dispatch:** a call to a method an interface declares, or that a subclass overrides, touches what any of the methods that implement or override it touch. So `shape.area` on a `Shape` touches what `Circle#area` and `Square#area` touch together.
- **The standard library** counts as its caller's, as for E0901; what it touches through the program's own code (a generic calling the program's `<=>`, an interface call landing in the program's type) is added.
- A proc's code counts for the function that writes it (as for E0901), not for a function that calls a proc it was given.

So the capabilities a drop's functions touch, counting the drop's own code and the standard library's, are those `rain audit` lists for it (a `@[Link]` alone uses `ffi` in `rain audit`, though no function calls it).

`rain query signatures` and `rain doc --brief` show it as a `# touches:` line under each function that touches something, and say once at the top that a missing line means nothing. In JSON (`rain doc --brief --format=json` and `signatures`), the strings stay as they were and lists beside them say what each touches: `functions_touches` beside `functions`, and per type `methods_touches` beside `methods` and `constructor_touches` (`[]` for nothing). Both commands now check as `rain check` does (writing its cache and index) to work it out; before, they only type-checked. Ownership and capability errors don't stop them; type errors do, as before.

`rain query touches NAME` prints each capability with the shortest chain of calls down to the code that uses it: each line is a call in the function above it (where, and the code), and the chain ends at the call into the standard library (`(std/os)`), or at the use itself (a C function, a raw pointer: `(C function cbrt)`). A call that dispatches shows the method it can run (`(could run Circle#area)`) and goes on in it. Another drop's files start with its name (`reflect:src/reflect.rn:12:5`). `--format=json`: `{"version": 1, "name", "functions": [{"key", "name", "file", "line", "touches": [...], "chains": [{"capability", "steps": [{"file", "line", "col", "code", "via", "callee", "library"}]}]}]}`, where `via` is `call`, `dispatch`, `std` (the chain ends in the standard library, `library` says where) or `use`. It checks first, as `rain check` does, also checking the bodies of the program's own code that the function reaches, so the calls can be found in them. `NAME` is as for `refs` (several functions can match: each is listed).

`rain context` shows the same `# touches:` lines from what the last clean `rain check` recorded, without checking bodies (docs/context.md, "What functions touch").

`rain ripple` ([ripple.md](ripple.md)) is the tracked form of `affected` and `dependents --all`: after a change, everything that depends on it, innermost first, with why and the tests that reach it, and review marks that last until something under them changes. It's a command of its own because it writes those marks; `rain query` only reads.

`affected` compares with `rain check`'s cache ([check-cache.md](check-cache.md)), so it needs a `rain check` first; after the next `rain check`, nothing is affected again. Comparing with version-control revisions (`--since`) may come later; `rain query changed` compares two snapshots of the definition index.

`refs` and `affected` check only the bodies that can matter: `refs`, those whose check-cache records say they name `NAME` (the index's dependencies), and `affected`, the bodies whose text changed and those whose records name one of them, directly or not. The other bodies are left out as `rain check` leaves them out, so their answers are the same as checking everything, and on a 20,000-line program much faster. Neither writes the cache or the index.

`definitions`, `dependents`, `callers`, `changed` (without `NEW`) and `snapshot` check the drop first, as `rain check` does (writing its cache and index), and answer from the index. Their JSON has `"version": 1`.

JSON answers have a `"version": 1` field. Locations are `{"file", "line", "col", "end_line", "end_col"}`.

## `rain fix`

`rain fix [PATH]` applies every fix a diagnostic marks as automatic: the ones whose `= fix:` line ends in `(rain fix applies this)`, such as a missing `require`, a misspelled keyword, a missing `override`, a method called without its `!` when the type has only the `!` one (`a.pop` to `a.pop!`, E0405), a `String` used again after it moved, outside a loop (E0301: a copy where it first moved, as in `[{"a", now.clone}, {"b", now}]`), a local whose later value's type includes its first one (E0403: the first assignment declares the wider type, `handed : String | Answer = "old"`), a `.clone` the code checks and behaves the same without (L0010: it's taken out; all of a function's together are sure to check), or a variable used after it moved into a proc or kept block (E0301; also a borrowed parameter one captures, E0305): it adds `NAME_copy = NAME.clone` on a line of its own before the statement that makes the proc and uses `NAME_copy` inside it. That one is offered only when the variable's type is `Clone`, the statement starts its line, the proc names the variable only by its name, and no `NAME_copy` is in sight. Then it checks again and repeats while there are more, up to ten rounds. Fixes that need a decision are left alone and reported with what's left.

- Edits that overlap an earlier one in the same round wait for the next round; two diagnostics with the same fix (one `require` for two names) apply it once.
- Files of the standard library are never edited.
- `rain fix FILE` with a `.rn` file inside a drop (one with a `rain.yml` above it) checks the whole drop, as `rain check` does, so the file's requires of other files of the drop resolve, and applies fixes in that file only; what it reports left is that file's diagnostics and the drop's errors. A file outside any drop is checked on its own. The MCP `fix` tool's `path` works the same way.
- It checks the drop's `test/` files too, as `rain test` loads them, so a missing `require` in a test file is fixed like one in `src/`. An E0216 between two test files also suggests a shared helper file (`test/helper.rn`) over requiring a test file.
- `--copies` also applies the `.clone` fixes of E0305 ("use a copy": storing a borrowed parameter) and E0306 ("keep a copy": keeping a value a getter, an element or a constant lends), which are otherwise left alone since taking ownership (`own name : String`) is the other answer. In application code a copy is nearly always what's wanted; if the type can't be copied, the next round's check says so. Without the flag nothing changes, but these fixes say `(rain fix --copies applies this)`, and what `rain fix` reports left says how many of its errors are such copies.
- `--dry-run` prints the first round's changes as a diff and writes nothing.
- `--format=json` prints `{"version": 1, "fixed": [{"code", "fix", "file", "line"}], "remaining": [diagnostics], ...}`.

It exits 1 if errors remain.
