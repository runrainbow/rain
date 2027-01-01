# The definition index

Source stays in plain `.rn` files. Beside them, `rain check` keeps a SQLite database holding every top-level and type-level definition of the drop: its name, kind, file, span, doc comment, four hashes and what it names after name resolution; and `rain test --cached` keeps test results there, by the hash of what each test reaches. It's option B of the content-addressed code ideas. The code is `crates/driver/src/index.rs` (building and writing it), `index_query.rs` (the queries) and `test_cache.rs` (cached tests).

The index only ever holds what the source gives back: **deleting it and running `rain check` again gives the same rows** (`crates/driver/tests/index.rs`, `rebuilt_index_is_the_same`, compares every row after deleting the index, after deleting the whole cache, and between two checks). Nothing in it is an original, with one exception kept for `rain ripple`: the `previous` table, the versions definitions had before they changed (below). Losing it only means the first `rain ripple` after that starts from now (docs/ripple.md).

## Where it is

`$RAIN_CACHE_DIR/index/HASH/index.db`, with SQLite's `index.db-wal` and `index.db-shm` beside it. `HASH` is the hash of the drop's folder (where its `rain.yml` is), or of a lone file's path, as for `rain check`'s cache (docs/check-cache.md). It isn't in the drop: `rain dev` watches a drop's files, and an index there would be a new binary file at every check. It isn't per compiler build either: its rows don't depend on the compiler (test results record the build they ran with). `rain cache trim` treats `index/HASH/` as one entry, shared by every compiler build (docs/cache.md). `RAIN_INDEX=0` turns it off.

`rain query snapshot FILE` writes a consistent copy (SQLite's `VACUUM INTO`), for comparing later.

## When it's updated

After each `rain check` whose program could be lowered (no type errors), and after the check `rain query definitions`, `dependents`, `callers`, `changed` and `snapshot` run first. It's worked out from what the check already has:

- the declarations and each definition's text (every check has them);
- what each function's body names after name resolution. A check leaves out the bodies its cache says are unchanged and clean, so the cache's records keep, next to each body's text hash, what it names (`refs`: `f:KEY`, `t:drop|Type`, `c:drop|NAME`), worked out once when the body is checked (`rain_hir::refs_of`: the ids met writing the checked body, as the check cache saves bodies). A record is used only under the same declarations' fingerprint and the same text, which is when the body would name the same things. Interface files keep the same list (format 3).

Before working anything out, the update hashes what the rows are made from: the declarations' fingerprint, the drop's files (paths and text) and every other drop's source hash (the standard library's by the compiler build when it isn't read from an interface file). If that's the `inputs` the index was last written from, nothing is done (`RAIN_TIMINGS=1`: `index: unchanged`). Otherwise the rows are worked out and compared one by one with the index's: a definition whose content (everything but its place) is the same but moved only has its file, span and doc lines updated; one whose content changed is written again with its dependencies; one that's gone is deleted. All of it in one transaction (`index: 1 definitions written, 3 moved`).

**Concurrency.** The database is in WAL mode: readers (queries, `rain test --cached`) read the last committed state while another process writes. A writer waits up to 2 s for another writer's transaction, then leaves the index as it is (`RAIN_TIMINGS=1` says `index not updated`); the next check writes it. `readers_work_while_another_process_writes` holds a write transaction open in a test and checks both.

**Cost.** `RAIN_TIMINGS=1 rain check` prints `index` (working the rows out) and `index write`.

## Schema (version 1)

The `meta` table's `schema` row holds the version. A database of another version (or none) has its tables made again, empty, at the next update: it only holds what the source gives back.

```sql
meta(key TEXT PRIMARY KEY, value TEXT)
  -- schema: "4"; drop: the drop's name; inputs: the hash of what the rows were
  -- worked out from; fingerprint: the declarations' fingerprint of the check that wrote it;
  -- drops: each dependency drop's name and source hash, a line each (not the standard
  -- library's); previous_drops: `drops` before it first changed (for `rain ripple`)
files(path TEXT PRIMARY KEY, drop_name, text_hash)
  -- path relative to the drop's folder (a lone file: its name)
definitions(key TEXT PRIMARY KEY, name, kind, drop_name, file REFERENCES files(path) ON DELETE CASCADE,
            line, col, end_line, end_col, start_byte, end_byte, doc_line, doc_end_line,
            text_hash, body_hash, signature_hash, definition_hash,
            content_hash,  -- the hash of everything but the place
            contract_hash)
dependencies(from_key REFERENCES definitions(key) ON DELETE CASCADE, to_drop, to_kind, to_name,
             PRIMARY KEY (from_key, to_drop, to_kind, to_name))   -- index on (to_drop, to_kind, to_name)
test_inputs(test, flags, input, hash, PRIMARY KEY (test, flags, input))  -- index on (input)
previous(key PRIMARY KEY, present, name, kind, file, line, col, end_line, end_col,
         body_hash, signature_hash, contract_hash, definition_hash, deps)
dep_drops(drop_name PRIMARY KEY, version)        -- each dependency drop, standard ones included
dep_definitions(key PRIMARY KEY, drop_name, name, kind, file, line, col, end_line, end_col,
                body_hash, signature_hash, contract_hash, deps)  -- index on (drop_name)
previous_dep_drops(drop_name PRIMARY KEY, version)
previous_dep_definitions(...the same columns as dep_definitions...)
touches(key PRIMARY KEY, caps, files)            -- what functions touch (below)
```

**What functions touch** (`touches`; added 2026-12-24; made on open, like `previous`, so the schema stays 3): what each function of the whole program touches (docs/query.md, "What functions touch"), as the check worked it out, for `rain context`, which checks only signatures (docs/context.md). One row per function key that touches something, or whose answer depends on a file of this drop other than the one it's in: `caps`, the capabilities' names joined by commas, and `files`, those files' paths (relative to the drop's folder), sorted, one per line. A function without a row touches nothing and depends on no file of the drop but its own. The `meta` rows `touches` (the compiler that worked it out: the standard library's code goes with it) and `touches_drops` (every drop of the program, one per line) say what it holds for; an index without them is written again at the next check, even when nothing else changed. Rows are compared with the old ones and only those that changed are written. On a large web app (12,000 functions in the program, 6,200 rows) working them out takes about 12 ms and the write about 25 ms.

**`previous`** (added 2026-11-10 for `rain ripple`, docs/ripple.md; made on open, so an index written before it gains it without being emptied): for each definition the index rewrote or removed, its row as it was (`present` 1, `deps` its dependencies as `drop TAB kind TAB name` lines), and for each it added, `present` 0. Only the first change of each since the table was last emptied is kept (`INSERT OR IGNORE`), so it's the code as it was then. A fresh index (no rows yet) records nothing. `rain ripple` empties it when it starts a list from it, and when a list catches up. It costs an update one insert per rewritten definition.

**Dependency drops** (`dep_drops`, `dep_definitions`; made on open, like `previous`): every drop the drop depends on, the standard drops and the core library included (not the `test/` folder's), with its version (its source hash; a standard drop read from source, the compiler build) and its definitions as the index keeps the drop's own, less tests and doc comments: key, name, kind, place (`file` relative to that drop's folder), body and signature hashes, and what each names (`deps`, as in `previous`; from the check cache's records, the drop's own or its interface file's; a function whose body an interface file left out and that no record covers names nothing). A drop's rows are worked out again only when its version changes (or the index has none yet), from what the check already has, so an update with no dependency changed does nothing more; the first update of a new index works them out for every dependency (the core library's 2,000 definitions are most of it). `rain ripple` compares them with where its list starts (docs/ripple.md, "Other drops"). `previous_dep_drops` and `previous_dep_definitions` keep a drop's rows from before its version first changed since `rain ripple` last took them, as `previous` does (nothing for a drop the index didn't have yet).

**Definitions.** For the drop's own code: types (`struct`, `class`, `module`, `enum`, `lib`, `c_struct`; an enum's variants are part of it), functions (`def`), instance methods (`method`), class methods (`class_method`), constants (`constant`) and tests (`test`, `property`, `fuzz`). Not yet: aliases, a `lib` block's C functions (part of the `lib`), fields (part of their type), top-level statements, and the `test/` folder's drop.

- `key`: the stable identity, as `rain check`'s cache keys functions: `drop|Cart#total/0`, `drop|Cart.new/1`, `drop|tax_for/1`, a method taking a block ending in `&`; `drop|Cart` for a type, `drop|LIMIT` for a constant, `drop|test "adds"`. A second definition with the same key gets `~2` (then `~3`), in file and position order.
- `name`: as people write it: `Cart#total`, `Cart.new`, `tax_for`, `Geo::Point`, `test "adds"`.
- Spans are 1-based lines and columns (`end_col` after the last character), and byte offsets. A function's span is `def` through `end`; a type's, its whole first declaration; a constant's, the assignment. `doc_line`/`doc_end_line`: the doc comment's lines right above (past `@[...]` lines), if any.

**Hashes** (20 hex digits of SHA-256):

| Hash | Covers | Changes when |
| --- | --- | --- |
| `text_hash` | the text from `def` to `end`, comments included: the hash `rain check`'s cache keys the body by; a constant's whole text; a type's own text (without its methods and nested definitions, but with the doc comments between them) | any character of it changes, a comment's too |
| `body_hash` | the body without the header (for `def f(x) = x + 1`, `x + 1`) and without comments, each line trimmed, blank lines dropped; a type's own declarations (fields, `include`s, without its methods and nested definitions, and without its members' doc comments and doc examples) and without its name; a constant's value | the code changes; not for a rename, a move, re-indenting or a comment |
| `signature_hash` | the kind and the header without the name or comments, whitespace collapsed (`def (amount : Int64) : Int64`); for a type the same as `body_hash` | parameters, types, defaults or return type change |
| `contract_hash` | its contract clauses (SPEC §3, "Contracts"): a method's `expects` and `ensures`, a type's `invariant`s, each with `dev` and its message, without comments, whitespace collapsed; empty without any. `body_hash`, `signature_hash` and a type's `text_hash` leave the clauses out, so a change to them alone shows here only (schema 2, 2026-12-16) | a clause is added, removed or changed |
| `definition_hash` | The kind, signature and body hashes (and the contract hash, when there is one), and the definition hashes of everything it names in the drop; a name in another drop counts as that name with the drop's source hash. Definitions that name each other (recursion) are hashed as one group, each with its own part | it, or anything it names, directly or not, changes |

Names don't count in `body_hash`, `signature_hash` or `definition_hash`, so a renamed definition keeps them; two definitions with the same code have the same hashes. A recursive function names itself in its body text, so renaming one changes its body hash.

**Comments don't count** in `body_hash`, `signature_hash`, `contract_hash` or `definition_hash` (schema 4 and listing version 2, 2026-12-24): a comment line, a trailing `# note`, a comment inside a multi-line header or a clause, and a type's members' doc comments and doc examples. The comments are the ones the lexer finds, so a `#` inside a string, an interpolation, a heredoc, a char or a regex literal is code and counts. So a rename that also edits a comment is still found as a rename (`rain query changed`, `rain merge`), and a comment-only edit changes no definition. Only `text_hash` sees comments, and everything that must notice any edit keys by text: `rain check`'s cache, a test's inputs (so editing a doc example runs it again; docs/testing.md), the hash `rain edit --expect` compares (docs/edit.md). An index of an earlier schema is emptied and filled again, and `rain query changed` refuses a listing of version 1 or an older snapshot, so old and new hashes are never compared.

**Dependencies.** What a definition names after name resolution, each once, by drop, kind (`function`, `type`, `constant`) and name (a function by its key without the drop: `Cart#total/0`, `Int64#+/1`; a type or constant by its full name). A function's: what its body and its parameters' defaults call and read, the types they use (inside unions, generic instances and proc types too), its signature's types and its owner type. Calling a generated constructor, getter or setter counts as naming its type; a default's thunk counts as what the default names. A type's: its fields' types and defaults, its parent, what it includes, its variants' fields. A constant's: what its value names. Names in the standard library and other drops are kept by name and drop.

## The listing (`rain query definitions --format=json`)

The stable format other tools read. Version 2 (version 1, until 2026-12-24, counted comments in the hashes; the fields are the same):

```json
{
  "version": 2,
  "format": "rain-definitions",
  "drop": "shop",
  "files": [
    {"path": "src/cart.rn", "text_hash": "948e3c944d6c6efcbfeb"},
    {"path": "src/main.rn", "text_hash": "be827498b213ec4a6239"}
  ],
  "definitions": [
    {
      "key": "shop|tax_for/1",
      "name": "tax_for",
      "kind": "def",
      "drop": "shop",
      "file": "src/main.rn",
      "span": {"line": 5, "col": 1, "end_line": 7, "end_col": 4},
      "doc": {"line": 3, "end_line": 4},
      "text_hash": "…", "body_hash": "…", "signature_hash": "…", "definition_hash": "…",
      "dependencies": [{"drop": "core", "kind": "function", "name": "Int64#///1"}]
    }
  ]
}
```

Definitions are in file and position order; dependencies sorted; `doc` is `null` without a doc comment; object keys may come in any order. A later version may add fields; readers should ignore ones they don't know. A change to what a field means, or a removed field, is a new `version`.

**`files`** (added 2026-11-13, in version 1) says which file texts the listing was made from: every file of the drop the index was written from, files with no definitions included, sorted by `path`. A drop's files are the ones its entry file reaches through `require`s (a `.rn` file under `src/` that nothing requires isn't one; `rain check` warns about it, L0001); the `test/` folder isn't in the drop. `path` is relative to the drop's folder (where `rain.yml` is), with `/` between folders; for a lone file without a `rain.yml`, its file name. With a file as `PATH` (`rain query definitions src/cart.rn`), only that file is listed, as only its definitions are.

`text_hash` is the file's bytes exactly as they are on disk (no newline or byte-order-mark changes; Rain reads source as UTF-8 and refuses a file that isn't), hashed with SHA-256, as the first 20 lowercase hex digits (the first 10 bytes of the digest). So a reader works it out from a file's bytes alone: `shasum -a 256 src/main.rn | cut -c1-20`, or in Rain `Digest::Sha256.hexdigest(text).byte_slice(0, 20)`.

Both the listing after a check and `--from-index` give the `files` table's rows: the texts the index was last written from. After an edit nothing has checked, or one that doesn't check, `--from-index` still lists the old texts' hashes, so a reader that compares them with the files it has (a saved version's) knows whether the listing is that code's. The same holds when the listing that checks first couldn't write the index (another `rain` held it).

## Test results

`rain test --cached` (docs/testing.md, "Cached tests") keeps its results in the content store since schema 3 (2026-12-16, phase 2 of the plan for Rain and agents; docs/check-cache.md, "The store"): per test key and flags (`dev panic=unwind target=…`, plus `seed=N` for a property test) and the hash of the test's inputs, whether it passed and its output, in the store of the compiler build, so a test that passed in any folder with the same inputs counts in every other. The newest sixteen results of each test and flags are kept, so undoing an edit finds the result from before it. The index keeps `test_inputs`: it lists each input (`drop|key`, `type drop|Name`, `const drop|NAME`, `drop NAME`) with its hash, so "which tests reach `send`" is one query on the `input` index.

## `rain ripple`

[ripple.md](ripple.md): after a change, every definition that depends on what changed (from `dependencies`, followed outward), innermost first, with why (signature or body) and the tests that reach it (by the same dependencies and `test_inputs`), and review marks that hold until something under an item changes. Its list and marks are kept beside the index (`ripple/HASH/`), not in it, since they can't be rebuilt; it starts a list from the `previous` table above.

## What it's meant to carry later

Not built here; each builds on these rows:

- **The shared build cache**: objects are already keyed by their IR's hash; a remote store looks them up by those keys, and the definition hash tells which definitions a change can affect.
- **`rain merge BASE OURS THEIRS`**: definitions matched by `key`, renames by `body_hash`, conflicts only where both sides changed one definition's `body_hash` or `signature_hash`.
- **History per definition**: a tool keeps the listing of each version; `rain query changed OLD NEW` gives "these functions changed", and `dependents --all` what a change to a definition touches.
- **Shipping code by hash**: `definition_hash` names a definition and everything under it; the receiver says which it has.
- **Option A (code in SQLite)**: rows are keyed by stable identities and content hashes, nothing in them depends on a file being the original, and every hash is computed from the definition alone, so a store holding definitions instead of files can fill the same tables.
