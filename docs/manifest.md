# rain.yml

Every drop (package) has a `rain.yml` at its root. `rain check` finds it in the current directory or the nearest parent.

`rain new NAME` makes a drop in a new (or empty) folder `NAME`: `rain.yml`, `src/main.rn` (a program) or with `--lib` `src/NAME.rn` (a library), `AGENTS.md` (the commands for coding agents) and `.gitignore` (`/bin/`, `/.rain/`). The starter passes `rain check` and `rain test` as written. The folder's name is the drop's name, so it must be snake_case, and it can't be a standard drop's (`json`), `core` or `main`.

```yaml
name: weather_app            # required, snake_case
edition: "2026"              # required
capabilities: [net, fs.read] # optional, default []

test:                        # optional
  jobs: 1                    # optional: tests rain test runs at once; default one per core
  cached: true               # optional: skip tests whose inputs are unchanged (rain test --cached)
  cache_outside: [fs.read]   # optional: outside-world use a cached test may still reach

panic: abort                 # optional: unwind (default) or abort
doc_examples: false          # optional: true (default) or false; false turns L0004 off
unneeded_clones: false       # optional: true (default) or false; false turns L0010 off
contracts:                   # optional
  release: dev-only          # optional: checked (default) or dev-only

dependencies:                # optional, default {}
  json_parser:
    path: ../json_parser     # a directory, relative to this file
    capabilities: []         # optional, default []: pure, no I/O at all
  http_client:
    git: https://example.com/http_client
    tag: v1.2.0              # optional: one of rev, tag, branch
    capabilities: [net]
```

## Fields

| Field | Type | Required | Meaning |
| --- | --- | --- | --- |
| `name` | string | yes | Drop name, `snake_case`. Other drops `require` it by this name, and its namespace is the name in CamelCase (`json_parser` → `JsonParser`, SPEC §3). |
| `edition` | string | yes | Language edition the drop is written for. Known: `2026`. May be quoted or plain. |
| `capabilities` | list | no | Capabilities this drop's own code may use (SPEC §12). |
| `dependencies` | mapping | no | Dependency name → dependency settings. |
| `test` | mapping | no | `rain test` settings: `jobs`, how many tests run at once (a whole number of at least 1) when `--jobs` isn't given. Without it, one per core. `cached: true` makes `rain test` skip tests whose inputs haven't changed since they last passed, as `--cached` does (`--no-cache` overrides it). `cache_outside`, a list of `fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`, `time`, `random` and `process`: the kinds of outside-world use a test may reach and still be cached (docs/testing.md, "Cached tests"). Only the main drop's is read. |
| `panic` | `unwind` or `abort` | no | What a panic does (SPEC §7). `unwind`, the default: it ends only its fiber, which unwinds, dropping what its frames own; `call_catching` can take it as a value, and `Http::Server` answers 500 for the one request. `abort`: any panic ends the program (the report, exit code 101), as Rust's `panic = "abort"`: functions get no landing pads and no unwind tables (Linux; macOS keeps its compact unwind table), the runtime is compiled with `RAIN_PANIC_ABORT`, and `call_catching` is a plain call. Binaries are smaller, and code with many drops runs a little faster. `--panic=abort` or `--panic=unwind` on `rain run`, `build`, `test` and `dev` overrides it. Only the main drop's is read: the whole program is built one way. |
| `contracts` | mapping | no | Contract clauses (SPEC §3, "Contracts"). `release: checked`, the default, keeps the drop's `expects`, `ensures` and `invariant` checks in release builds; `release: dev-only` leaves them out of release builds, as if each were written `dev`, and `rain audit` says so. Each drop's own setting applies to its own clauses. |
| `doc_examples` | `true` or `false` | no | Whether `rain check` reports L0004, a public declaration without a ` ```rain ` doc example, in this library drop. `true`, the default, reports it; `false` turns it off for this drop only and checks everything else as before. The standard library has no `rain.yml`, so `rain test --std-docs` still fails on a missing example. `rain explain L0004`. |
| `unneeded_clones` | `true` or `false` | no | Whether `rain check` reports L0010, a `.clone` the code checks and behaves the same without, in this drop (and its tests). `true`, the default, reports it; `false` turns it off for this drop only. `rain explain L0010`. |

Dependency settings:

| Field | Type | Meaning |
| --- | --- | --- |
| `path` | string | Directory of the dependency, relative to this `rain.yml`. |
| `git` | string | Repository URL. |
| `rev` / `tag` / `branch` | string | Pin a `git` dependency; at most one. |
| `capabilities` | list | Capabilities granted to the dependency. Omitted means none. |

Exactly one of `path` and `git` is required. There is no registry in v0.

## Git dependencies and `rain.lock`

A `git` dependency is fetched with the system `git` when a `require` first needs it: one mirror clone per repository in `$RAIN_CACHE_DIR/git/repos/` and one checkout per commit in `$RAIN_CACHE_DIR/git/checkouts/` (the default cache is `~/.cache/rain`). Without a pin it follows the repository's default branch.

`rain.lock`, next to the main drop's `rain.yml`, records every dependency the drop requires, by name, except a drop inside a git dependency's own repository, which that dependency's commit and hash cover. Commit it:

```yaml
# rain.lock: the exact sources of this drop's dependencies, written by
# rain. Commit it; `rain update` resolves git dependencies again.
greeter:
  git: https://example.com/greeter
  pin: "tag v1.2.0"
  commit: 113d45b5cc0ec3438aefb4128035b93b029b7f5d
  sha256: 6fb2530fac58b837c0a3abecf05297f4650aec8d721e63563f5d84359ec156c2
json_parser:
  path: ../json_parser
```

- A git dependency builds from its locked `commit` while its `git` and pin in `rain.yml` match the lock; a changed URL or pin is resolved again. `sha256` covers the checkout's files (each path, length and bytes, sorted, without `.git`): files that don't match are checked out again, and a commit whose files still don't match is E0808.
- A path dependency's `path` is relative to the main drop's folder, also for one only another dependency requires: when `../shop/objects` names `../../contract`, the lock records `../contract`. A path the main drop names itself is kept as written. Worked out without following symlinks; an absolute path stays absolute.
- `rain update [NAME...]` fetches and resolves every git dependency (or those named) again and rewrites `rain.lock`, printing what changed (`updated greeter: 113d45b5cc0e -> 554afcf18a72`).
- Any command that loads the drop writes `rain.lock` when it changed, and drops entries for dependencies no longer required. A git dependency that can't be fetched or checked out is E0807.

### Offline: `RAIN_OFFLINE=1` and `--offline`

With `RAIN_OFFLINE=1` in the environment, or `--offline` on any command (`rain check --offline`, `rain --offline test`), rain uses only what `rain.lock` and the cache already have and never reaches another repository: not in `check`, `context`, `doc`, `query`, `test`, `run`, `build`, `ripple`, `drafts`, `merge` or anything else that loads a drop.

- A locked dependency whose checkout is cached is used as always. One whose checkout is gone but whose commit is in the cached clone is checked out again from that clone (git copies from the cache's own folder, with `GIT_ALLOW_PROTOCOL=file`).
- A dependency that isn't in `rain.lock` (or whose URL or pin in `rain.yml` no longer matches it), or whose locked commit isn't cached, is E0807: "`greeter` isn't locked in rain.lock ..., and RAIN_OFFLINE is set, so rain won't fetch it from URL". Run `rain update` (or any command that loads the drop, such as `rain check`) once without it to fetch it. A pin isn't resolved from an old clone in the cache, since rain.lock would then record what that clone had.
- `rain update` is refused: it exists to fetch.
- Any value but empty and `0` turns it on (`RAIN_OFFLINE=true` doesn't silently mean off). Commands rain runs as itself (`rain mcp`'s tools) get `RAIN_OFFLINE=1` when it's on.
- It's about what rain fetches: a program or test that rain runs can still use the network itself (tests run through `rain mcp` only with `--allow-writes`, where the drop is trusted).
- `rain mcp` without `--allow-writes` sets it for every command it runs (docs/mcp.md, "Offline"). It runs commands on drops someone else may have written, whose `rain.yml` would otherwise choose URLs for `git clone`.

## Capabilities

`fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`. Each may be listed once. The compiler infers which capabilities each drop's code uses (a socket call uses `net`, a C call `ffi`; standard library code counts as its caller's, so `Http::Server#listen` uses `net`) and reports E0901:

- where a drop's code uses a capability its `rain.yml` doesn't list;
- at a dependency's entry, when it isn't granted something its own `rain.yml` lists;
- at a dependency's entry, when the drop grants it something the drop doesn't have itself.

A raw pointer operation in `unsafe` code and an `@[Link]` annotation use `ffi` too, even without a C call. A dependency must be listed under the `name` its own `rain.yml` gives, two folders can't be drops of the same name, and a dependency can't be named like a standard drop (E0809), since grants are by name and `require "uri"` must always mean the standard drop.

A single `.rn` file run without a `rain.yml` has every capability. `rain audit` lists, for the drop and each dependency, what it lists, uses (and where) and grants, with every `unsafe` block and C import.

## YAML subset

`rain.yml` is read by a strict YAML subset so every file has one meaning and every error has an exact location:

- Allowed: block mappings, block lists (`- item`, at the key's indentation or deeper), one-line flow lists of scalars (`[a, "b"]`, trailing comma allowed), the empty mapping `{}`, plain, `'single'` and `"double"` quoted strings (escapes `\" \\ \/ \n \t`), `#` comments (at line start or after a space), a leading `---`.
- Rejected with E0801: tabs in indentation, anchors (`&`), aliases (`*`), tags (`!`), block scalars (`|`, `>`), flow mappings with content, multi-line values, mappings inside list items, duplicate keys, more than one document.
- `key:` with nothing after it, `~` and `null` are null; an empty `capabilities` or `dependencies` is the same as leaving it out.

## Errors

| Code | Problem |
| --- | --- |
| E0001 | `rain.yml` not found or unreadable |
| E0801 | Not valid YAML, or YAML outside the subset |
| E0802 | Unknown field, missing `name`/`edition`, or wrong shape |
| E0803 | Drop or dependency name isn't `snake_case` |
| E0804 | Unknown edition |
| E0805 | Unknown or repeated capability |
| E0806 | Dependency without exactly one of `path`/`git`, or bad pin |
| E0807 | A git dependency can't be fetched or checked out, or `rain.lock` can't be written |
| E0808 | A git dependency's files don't match `rain.lock`, or `rain.lock` isn't valid |
| E0809 | A dependency's `rain.yml` names another drop than its key, two folders are drops of the same name, or a dependency is named like a standard drop |
| E0810 | Drops require each other in a cycle (`app -> b -> c -> b`), the main drop included; a diamond isn't one |

`rain explain <code>` has examples for each.
