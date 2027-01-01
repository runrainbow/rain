# `rain check`'s cache

`rain check` remembers which function bodies it found clean, and the next check leaves those out. A check with the cache reports exactly what a full check would; `tests/cli.rs` (`check_cache_matches_full_check`) edits a project step by step and compares the two after each edit, and `check_cache_random_edits_match_full_check` makes 40 seeded random edits to `tests/fixtures/ownership_cache.rn`, comparing after each.

"Clean" covers everything: type checking, lowering (arena escapes, `Send`, `resize!`) and the ownership checker. So the same records also let the ownership checker leave out functions whose bodies are checked anyway (see "Ownership results").

## When a body is left out

All of these must hold:

- **Same declarations.** Records are grouped by drop, and a drop's group is used only under its fingerprint: its interface hash and those of every drop it depends on, transitively (docs/interfaces.md, "Hashes"). The interface hash covers every type, signature, field, constant and kept body in the drop's files (as `rain_hir::strip_file` keeps them), each file's requires and embedded files, and its manifest. Positions don't count, so moving code around changes nothing. A one-line method (`def f = expr`) is kept whole, as is a field's default (code calling `new` without it gets a copy of it). An edit to one drop's declarations keeps the records of every drop that doesn't depend on it (until 2026-11-03 one fingerprint covered the whole program, so any signature edit re-checked every body, the standard library's included).
- **Same text.** The function's definition, `def` through `end`, hashes the same.
- **Same inlined code.** Generic functions and methods that yield become part of their callers when lowered, so a caller is left out only if those callees' bodies are unchanged and were clean too (transitively).
- **Same generic code compiled for it.** Lowering compiles generic code for the types a function uses: what it calls, and also what its interface values' vtables, its values' `finalize` methods and its fibers need, following instances to what they reach in turn. Each record lists those generic functions (`insts`), and a function is left out only if each is unchanged and clean (transitively, as above). An instance finds problems the generic code's own check can't, such as `resize!` on an `Array(T)` once `T` is `String` (E0314).
- **Where it is doesn't matter.** A body using `__FILE__`, `__DIR__` or `__LINE__` is always checked: their values depend on where it is, which its text doesn't say (until 2026-11-03, a moved function kept its old line).
- **Clean last time.** No diagnostic of any severity pointed inside it, and none came from its own lowered code, wherever it points: a parameter's default or a field's default copied into it, or generic code compiled for its types (`check_cache::found_in`, from `rain_mir::Program::diag_fns` and the checker's per-function results). Warnings are reported again because their functions are always checked. The clone lint (L0010) runs with the ownership checker on the functions it checks, and its warnings count as that function's results, so a function with one keeps no record; one without has nothing to report until its key changes (what the lint reads, the body and the types' declarations and derives, is in the key).
- **Looked at by the clone lint, where it applies.** L0010 covers the drop being checked and its tests, not dependencies, nor a drop with `unneeded_clones: false`. A record says whether the lint looked at its function (`linted`), and one that says no isn't used while the lint covers its drop: "clean" says nothing about clones then. The other way round it is used. *Since 2026-12-25:* before, a library checked as a dependency first, or with the setting off, kept quiet about its clones when it was checked itself.
- **Its own key.** Keys are `drop|Type#method/arity`, with `&` after a method that takes a block (`core|Range#step/1&`), so `Range#step(by)` and `Range#step(by, &)` differ. Functions that still share a key (same name and arity, both with a block or neither) get no record and are always checked: one's record or saved body must never stand for the other.

Bodies of generic and yielding functions that checked code calls are checked anyway, and so is the generic code a checked function's record says its lowering compiled last time (`BodyCache::needs`). If lowering still meets an instance of generic code whose body was left out (a new interface value of a generic struct), `rain check` checks that body (`rain_hir::Partial::check_more`) and lowers again, so its instance is compiled as in a full check (`timing: checking N left-out bodies that instances need`). Return and block types inferred from bodies (private methods) are compared after checking; if one changed, the check runs again without the cache.

## Ownership results

The ownership checker (`crates/mir/src/borrowck.rs`) runs over each MIR function on its own: its verdict depends on that function's MIR and the struct layouts the MIR names, nothing else. Lowering records where each MIR function came from (`rain_mir::Program::origins`: the HIR function whose body, check-only copy, instance, proc or spawned block it is). The checker (`rain_hir`) lists the functions whose records passed every rule above (`Program::unchanged`), whether their bodies were then left out, loaded or checked anyway. The ownership checker leaves out every MIR function lowered from one of them, except instances (never checked: their check-only copy is). A function with a diagnostic has no record, so it's always checked.

That's sound because a record exists only if its function was clean when the record was made, and every input the function's MIR depends on is in its key:

| What lowering and the ownership check of a function read | Where it's keyed |
| --- | --- |
| Its own body: the text from `def` to `end` | text hash |
| Its HIR body (from the type checker): its text and the declarations | text hash, fingerprint |
| Signatures it calls: parameter modes (`own`, `mut`), return types, defaults (copied into each call) | fingerprint (the whole header, defaults included; a one-line `def`'s expression left out, as a body) |
| Types: fields and their types, which types are copied (structs whose fields all are, without `finalize`), classes, `finalize`, unions, interfaces and what includes them | fingerprint (`copy=` is in it; `finalize` is a method there) |
| Getters' lending (a getter lends its field; through an interface a copy) and what a method's body kind is (getter, setter, constructor, C function, abstract) | fingerprint (each function's body kind) |
| Field defaults lowered where `new` is called without them | fingerprint (the default's whole text) |
| Bodies of yielding methods inlined into it, and of their own inlined callees | `deps`, transitively |
| Generic callees (their instances) and other generic code compiled for its types | `deps` and `insts`, transitively |
| Return types and block types inferred from bodies; constants' types | compared after checking (`inferred`); a change checks everything again |
| Arena region tags, drop elaboration, union lending, interface boxing | computed inside its own lowering from the above |
| Struct layouts (fields, `finalize`) the checker looks up | made from the declarations; numbering may differ, contents don't |
| Template files (`template`, `embed`) | not keyed: bodies using them are always checked |

Also, lowering treats a body the cache left out like one that's there wherever only its presence matters (an abstract class's vtable slots, calls through an abstract class value), so the MIR of the functions a check does lower is what a full check lowers.

`rain check` doesn't lower unchanged generic code at all: its check-only copy exists only for the ownership checker, so it's a stub (`rain_mir::lower::lower_for_check`), and its record stays as it was. Builds lower everything as before (their output must stay the same byte for byte).

With `RAIN_TIMINGS=1`, every command prints `timing: ownership reused N of M functions`.

## Capabilities

Capability checks need every function's calls. Each record keeps the capabilities the function uses (counting standard library code it calls) and where its own code first uses each, relative to its start. Skipped functions contribute those, so E0901 points at the same place it would in a full check. The same per-function capabilities, with what each record says its function names, are what each function touches is worked out from after the check (docs/query.md, "What functions touch"), so that answer doesn't depend on what the cache left out either.

## The store

*Since 2026-12-16 (phase 2 of the plan for Rain and agents).* Records and saved bodies live in the content store, one SQLite database per compiler build: `$RAIN_CACHE_DIR/store/ID/store.db` (default `~/.cache/rain`; ID is the compiler build, docs/cache.md), in WAL mode (many readers, one writer at a time; on a local disk only). They're filed by what they cover, not by the folder they were made in, so every folder on the machine (each copy of a repository) finds the work any other did with the same code:

- `records`: per drop fingerprint (the drop's declarations and its dependencies' interface hashes, docs/interfaces.md), function key and text hash: the inlined dependencies, the generic code compiled for it, capabilities and first uses (relative to the function's start), and what it names. A key may have several, one per text hash and *context*, the text hashes of what the function inlines (its generic and yielding dependencies, and generic code compiled for it) when it was saved: a check takes the one matching today's text and context. A save adds no record for a function when anything it inlines had a problem in that check, and deletes the rows (under today's text) of code that had one, so a clean record from another state can't stand for it: before the store, each save simply replaced the last.
  *Since phase 3:* a record also holds under another fingerprint of its drop, which a signature edit makes, when what it uses is declared as it was (`uses`: its own signature and its type's declaration, and the declarations of everything it names, functions' signatures, types with their methods' names, constants as written, or inlines) and every drop declares the same names (`names`, from the syntax trees: functions by name, types, members, fields, constants, aliases, includes, C functions, with the manifests and requires). So a signature edit re-checks the code that uses what changed, and keeps every other record. What bodies infer (a private method's return type, a constant's type) isn't known when a check starts: `uses` leaves it out, and after the check each function and constant the record's fingerprint and today's both have must infer what it did then, or the check runs again without the cache. A declaration added, removed or renamed changes `names`, and the drop is checked as before.
- `bodies`: per drop fingerprint, key and text hash, the checked body ([`rain_hir::encode_body`]). A body only goes with the record of the same text hash.
- `refs_only`: what a function without a record names (one with a diagnostic, or sharing its key), for the definition index.
- `inferred`: per drop and fingerprint, the types its bodies inferred (as text, union members in a fixed order): a check that reused records compares them, and checks again without the cache if they differ.
- `test_results`: `rain test --cached`'s results (docs/index.md), with the real files each test read through its in-memory ones and their hashes (`files`; docs/testing.md, "A test's files"; schema 3).

Rows hold no paths or positions. A save writes its drops' rows in one transaction, marking them used; rows no save has used for 30 days are dropped, at most once a day; the whole file goes with its compiler build (docs/cache.md). A missing, unreadable or other-schema store counts as empty. Dependencies with an interface file keep their records there, as before.

What stays per project is what the last check there saw, `$RAIN_CACHE_DIR/check/ID/<hash of the project's path>.json`: the format version (6), the compiler, the whole program's fingerprint and each function's text hash, for `rain query affected`. It's written after a check whose program could be lowered; a check with type errors keeps the previous file.

Before the store (format 5 and earlier), that file held the records themselves, with a `.bodies` file beside it, so each folder started cold: a new copy of a large web app took 2.17 s to check, as long as with an empty cache.

`RAIN_TIMINGS=1 rain check` prints each phase's time and `timing: cache reused N of M function bodies`.

## Builds

`rain build` and `rain run --release` keep their output when nothing changed at all (docs/native.md, "Unchanged rebuilds"). Otherwise they use this cache too, but can't leave a body out: every function they generate code for is lowered. So next to each record the cache keeps the function's checked body, and a build loads the bodies of functions that would be left out instead of checking them. Everything after checking runs as in a full build, so the binary is the same, byte for byte; only the ownership checker leaves out the functions whose results the cache kept (loaded bodies, and others it says are unchanged). A build saves the cache as `rain check` does, so either can follow the other.

A saved body is the checked tree (`rain_hir::Body`) in `postcard`'s binary format, with:

- **Spans relative to the definition's start** (`rain_diagnostics::span_codec`), so code that moved down a file or into another position loads at its new place.
- **A table of the names it refers to**: types, functions, constants and generic parameters, by name (`drop|Type#method/arity`), looked up again in the loading program, which may number them differently (another project requiring the same drop: interface files load bodies the same way).
- **A table of the interned types it uses**: unions, generic instances (`Array(Int64)`) and proc types, whose ids depend on the order a check met them in. Loading interns each again, the types it's made of first, and reads the body with today's ids. A union refers to its members by position, so a union whose members come out in another order today has those positions in the body renumbered (`case ... in`, a member read as a field, a scope's failing members). Loading treats the bytes as untrusted: an id, local, field or member out of range, or a span outside the definition, fails the load (and the function is checked).

Loading also does what checking the body would have done outside it: a regex literal the body keeps (`re = /x/`) records the `clone` that copies its hidden constant. Functions whose block type is inferred from their body are always checked.

`rain test` loads bodies, and reuses ownership results, the same way, from a cache file of its own (`check/ID/HASH-test.json` and `.bodies`): its project also has the `test/` drop and the doc tests, so sharing `rain check`'s file would make each throw the other's records away. The fingerprint its tests' reach hashes use (`--affected`) leaves out the doc tests' generated file, as before (`CheckCache::tests_print`).

Bodies refer to functions by number, which the fingerprint keeps the same from one save to the next load. The records and bodies are two files, replaced one after the other, so the records keep a hash of the bodies file saved with them: a check that runs while another saves, and reads one save's records and another's bodies, loads no bodies (they may be numbered for another program). `crates/driver/tests/native.rs` (`check_cache_bodies_match_their_records`).

A body that can't be loaded (no saved body, another hash, a union in another order, a bodies file of another save) is checked as usual. With `RAIN_TIMINGS=1` a build prints `timing: build loaded N of M function bodies`. `crates/driver/tests/native.rs` (`cached_builds_match_full_builds`) checks after each edit that a build with a kept cache makes the same binary as a build from an empty cache, and that edits leaving the declarations as they were (a comment, code moved down a file, one of several bodies changed) load bodies. `cached_builds_match_full_builds_with_ownership_errors` does the same for edits that make ownership errors appear and go (the edited function's own, or an unedited one's through a declaration, an inlined callee, generic code compiled for it or a field's default), and `warnings_are_reported_every_run` checks that a warning comes back on every check when builds share the cache.

## `rain dev`

A full build (at the start, and after an edit outside bodies) checks every body, since its session keeps them all for later fast rebuilds, but consults the same cache file as `rain check` (`Session::check` with the cache: nothing is left out, unchanged bodies are only listed). The ownership checker leaves out code lowered from unchanged bodies, and the cache is saved, so a later full build, `rain check` or `rain build` can use it. The fast path is as before: it lowers and checks only the changed functions and what inlines them. `tests/cli.rs` (`dev_paths_report_the_same_ownership_errors`) checks that an ownership error found by the fast path is reported the same way by the full build that follows.

## What it doesn't save

The drop being checked's files are parsed, and every drop's declarations collected and resolved, on each run; dependencies with an up-to-date interface file aren't parsed (docs/interfaces.md). `rain dev` keeps parsed files in memory between checks.
