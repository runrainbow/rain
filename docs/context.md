# `rain context`

`rain context [FILE] [--format=json] [--budget TOKENS] [--prelude]` prints the surface one source file relies on: for each of its direct requires, where it comes from, the capabilities involved, and every declaration the file can use from it, as Rain source without bodies, with the first paragraph of each doc comment. An agent about to edit `FILE` learns the APIs it will call, with their `own`/`mut` parameters, `!` and `into_` methods, block types and `forall` constraints, without reading their source (SPEC §16).

Without `FILE` it describes the current drop's entry file (`src/main.rn` or `src/NAME.rn`); a drop folder means that drop's entry file.

On a page of a web app (2026-11-03), the source of its four requires is 212 KB (about 53k tokens); `rain context` prints 66 KB (about 16.6k tokens), 33 KB (8.3k) with `--budget 9000`, in about 60 ms. On a bigger one (2026-12-24, 128 KB of output) it takes about 0.4 s, about 20 ms of it reading what functions touch (below), on a busy machine: 425 ms before that was added and 427 ms after, medians of 15 runs taken in turn.

## What it prints

The file's direct requires, in the order the file writes them, each once. A section per require:

- **A header** naming the require and where it comes from: a standard drop (`std/json, a standard drop`), a dependency by name with its `rain.yml` source (`drop reflect, path ../reflect-framework`; for git, the URL, pin and the commit `rain.lock` holds), or a file of the same drop (`src/pages/_lib/teams.rn in this drop`, relative to the drop's folder). Then how many top-level declarations it has and its size in tokens in full (the lines after the header, docs included).
- **Capabilities.** For a dependency: what its `rain.yml` lists and what this drop grants it. For a standard drop: none to grant, since what standard code uses counts as the caller's use (SPEC §12), and for `tls`, `compress` and `zstd`, what their C calls count as. Where a drop's code actually uses each capability needs a full check; `rain audit` lists it. Files of the same drop have no line: the drop's own list is at the top.
- **Errors**, when the require's files have any: how many, and the first one's code, location and message (``# errors: 1 (first: E0402 at src/badlib.rn:4:13: unknown type `Nope`)``).
- **Types from indirect requires**: types from drops or files the file doesn't require itself that appear in this section's signatures, with where they're from (`Http::Request (std/http)`, `Point (src/models.rn)`). Indirect requires aren't expanded.
- **Declarations**, in source order:
  - constants with their types (`Reflect::TEXT_TYPE : String`);
  - aliases, as written (`alias Reflect::SqlValue = String | Int64 | Float64 | Nil`);
  - types: `struct`, `class` (with `abstract` and `< Parent`), `enum` with its members, `module` (an interface when it has abstract methods); then the interfaces each includes, its fields' accessors (`getter name : String`), its generated `new` with its named parameters, and its public methods, a derive's included;
  - functions with full signatures. Another drop's functions are written as they're called, `def Reflect.redirect(location : String, status : Int64 = …) : Reflect::Response`.
  - a method, function or generated `new` that keeps a block given to it (SPEC §8: it doesn't yield, and a block would be the proc for its one unfilled proc parameter) ends with a comment naming that parameter: `def self.new(handler : Http::Request -> Http::Response, ...) : Http::Server  # keeps a block: handler`. Such a block moves in what it captures and only reads it, as a `->` proc does. In JSON the declaration has `"keeps_block": "handler"`, and its `signature` has no comment. `rain doc --brief` writes the same comment, in its JSON strings too.
  - what a function touches (below) is a comment on the line after its declaration, indented: `# touches: fs.read, net`. A function that touches nothing has no line. In JSON, every function, method and generated `new` has `"touches"`: the capabilities' names (`[]` for none), or null when it isn't known.
  - contract clauses (SPEC §3, "Contracts") follow their declaration, indented: a method's `expects` and `ensures`, then those it inherits from the method it overrides or implements, each ending `# from Shape#scale` (with `(by is factor)` when the parent names a parameter differently); a type's `invariant`s follow its header. In JSON a declaration has `"contracts": [...]`. `rain doc --brief` and `rain query signatures` show them the same way (in `rain doc`'s JSON, as lines of the declaration's string, and `invariants` per type).

  Names are written as the file writes them: another drop's types carry its namespace (`Json::Any`). A file of the same drop shows its drop-private declarations too, marked: top-level ones and constants with `private` (`private def double(x : Int64) : Int64`, `private MAX_SLOTS : Int64`; `private` there means visible in the drop, SPEC §3), and a type's `private(drop)` methods, accessors and `new` with `private(drop)` (`private(drop) def take! : Int64`); other drops show public declarations only. Type-private methods are never shown.

The first lines say which file and drop this is, the drop's capabilities, the file's own errors, if any, and where what functions touch comes from (below). The core prelude (`String`, `Array`, `Hash`, ...), which every file sees without a require, isn't listed unless `--prelude` adds it as a last section, `core`. The last line gives the total and what the budget cut:

```
# rain context: src/pages/[team]/page.rn in drop shop
# shop's rain.yml lists capabilities: ffi, net, fs.read, fs.write, env
# the core prelude (String, Array, Hash, Int64, ...) isn't listed; --prelude adds it
# `# touches:` lines are from the last clean `rain check`; a function without one touches no capability (fs.read, fs.write, net, env, exec, ffi)

# == require "json": std/json, a standard drop; 17 declarations, ~1690 tokens ==
# capabilities: none to grant (a standard drop: what it uses counts as this drop's use; `rain audit` lists uses)
# A JSON value of any kind.
enum Json::Any
  include Clone
  ...
  Bool(value : Bool)
  ...
  # The value for `key` in an object, or the element at index `key` in an
  # array, copied. Panics for anything else or a missing key.
  def [](key : Int64 | String) : Json::Any
  ...
end
# Parses JSON text (RFC 8259: one value, with whitespace around it).
def Json.parse(text : String) : Json::Any | Json::ParseError
...

# == require "reflect": drop reflect, path ../reflect-framework; 116 declarations, ~12206 tokens ==
# capabilities: reflect's rain.yml lists ffi, net, fs.read, fs.write, env; shop grants it ffi, net, fs.read, fs.write, env
# types from requires this file doesn't make: Http::Request (std/http), Http::Response (std/http), Http::WebSocket (std/http)
...
struct Reflect::Request
  getter http : Http::Request
  getter params : Hash(String, String)
  ...
  def db : Reflect::SqlError | Reflect::Db
  def sign_in(own response : Reflect::Response, user : Reflect::User) : Reflect::SqlError | Reflect::HttpError | Reflect::Data | Reflect::Response
  ...
end
...

# == require "../_lib/teams": src/pages/_lib/teams.rn in this drop; 11 declarations, ~2050 tokens ==
# types from requires this file doesn't make: LitContract::Protocol::Match (drop lit_contract), ShopError (src/pages/_lib/schema.rn)
...

# ~16589 tokens (bytes / 4); budget none; cut: nothing
```

## What functions touch

Each function, method and generated `new` shows the capabilities (`fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`) its code uses, directly or through anything it calls, as `rain query touches` and `rain query signatures` work them out (docs/query.md). Nothing is written in signatures for this.

Working it out needs bodies, and `rain context` checks only signatures (that's what keeps it fast and lets it run while the code is broken). So it shows what the last clean `rain check` recorded in the definition index (docs/index.md, "What functions touch"), and only where that still holds:

```
# `# touches:` lines are from the last clean `rain check`; a function without one touches no capability (fs.read, fs.write, net, env, exec, ffi)
# changed since: src/pages/tasks/page.rn; functions whose code is there, or reaches it, say unknown
...
  def self.fetch(city : String) : Int64
    # touches: net
  def self.refresh(city : String) : Int64
    # touches: unknown, changed since the last clean `rain check`
```

- **Nothing recorded, or it all may be wrong:** no clean check of the drop has run since this was added, the index is off (`RAIN_INDEX=0`), the compiler isn't the one that recorded it, or another drop's files changed since (their source hash isn't the one the index has). Then there are no `# touches:` lines, and the header says why (`# what functions touch (...) isn't shown: drop \`reflect\` changed since the last clean \`rain check\` (run it again)`).
- **Files of this drop changed since** (their text's hash isn't the index's, or they're new): listed in the header (the first five, then how many more). A function written in one of them, or whose answer depends on code in one of them (it calls it, or a call can dispatch to it), says `unknown`; the rest are shown. The file being edited usually is one, but other files' functions seldom reach a page's code.
- **A drop that wasn't part of the program at the last clean check** (a `require` added since): its section says `# touches: unknown, ...` once and its functions have no lines.

It never works anything out from a broken program, and it never guesses. Reading the index and hashing the drop's files takes about 20 ms on an app of 177 files.

In JSON, the top level has `"touches": {"from": "the last clean rain check", "known": true, "why_not": null, "changed": [paths]}`; a function that isn't known has `"touches": null`.

## While the code is broken

It's meant for the middle of an edit, when the file usually doesn't compile:

- The file is loaded as its drop's only entry, so only the files it reaches through requires are read: a broken file elsewhere in the drop, or one nothing requires, changes nothing.
- Its requires are read even when it doesn't parse: from the parser as far as it gets, and from lines that are only `require "..."` when it stops early.
- Only signatures are checked (and what a signature needs: private methods' inferred return types, constants, field defaults); bodies aren't, so a body that doesn't type changes nothing either.
- A require whose drop or file has errors is printed as far as it could be collected, with its errors counted (errors found by parsing, the naming checks and signatures: run `rain check` for the rest).
- A require that can't be loaded (a missing file, a drop that isn't a dependency) is still named, with its error.

What functions touch comes from the last clean check, as above.

It exits 0 when it printed context, even if the file has errors, and 1 when the file can't be read (or its drop's `rain.yml` has errors, which are printed) or nothing could be collected (every require failed to load). It writes nothing: not `rain.lock`, not the check cache.

## `--budget TOKENS`

Tokens are estimated as bytes / 4 (rounded up), of the human output without its last line. Over the budget, it cuts in this order, never in the middle of a section:

1. Doc comments come off, one section at a time, from the last require back to the first (the header says `docs cut`).
2. If that isn't enough, whole sections collapse to their header line, again from the last require back (`collapsed`). The header still says how many declarations the section has and how many tokens it would take in full.

It stops as soon as the output fits. Every require is always named: when the headers alone are over the budget, a note says so (`# note: naming every require takes ~162 tokens, over the budget of 50`). The last line lists what was cut. Without `--budget`, nothing is cut. With `--prelude`, `core` is the last section, so it's cut first.

## `--format=json`

One JSON object on stdout (keys sorted). The budget cuts the same things as in the human output, measured on the human output's size.

```json
{
  "version": 1,
  "file": "src/main.rn",
  "drop": "app",
  "capabilities": ["net"],
  "file_errors": {"count": 0, "first": null},
  "prelude": false,
  "touches": {"from": "the last clean rain check", "known": true, "why_not": null, "changed": []},
  "tokens": {"estimate": "bytes / 4 of the human output", "total": 1904, "budget": null, "over_budget": false},
  "cut": {"docs": [], "collapsed": []},
  "sections": [
    {
      "require": "lib",
      "kind": "drop",
      "name": "lib",
      "source": {"drop": "lib", "path": "../lib"},
      "capabilities": {"listed": ["net"], "granted": ["net"], "standard": false},
      "errors": {"count": 0, "first": null},
      "indirect_types": [],
      "declaration_count": 2,
      "tokens": 74,
      "docs_cut": false,
      "collapsed": false,
      "declarations": [
        {
          "kind": "struct",
          "name": "Lib::Greeting",
          "signature": "struct Lib::Greeting",
          "doc": "A greeting.",
          "file": "src/lib.rn",
          "line": 4,
          "members": [
            {"kind": "getter", "name": "name", "signature": "getter name : String", "doc": "Who is greeted.", "file": "src/lib.rn", "line": 6, "touches": []},
            {"kind": "new", "name": "new", "signature": "def self.new(name : String) : Lib::Greeting", "doc": null, "file": "src/lib.rn", "line": 4, "touches": []},
            {"kind": "method", "name": "hello", "signature": "def hello : String", "doc": "Says hello.", "file": "src/lib.rn", "line": 9, "touches": []}
          ]
        }
      ]
    }
  ]
}
```

- `kind` of a section: `std`, `drop`, `file`, `prelude` (`--prelude`'s `core`) or `unresolved` (a require that couldn't be loaded; its `errors` say why).
- `source`: `{"std": NAME}`, `{"drop": NAME, "path": P}`, `{"drop": NAME, "git": URL, "pin": P, "commit": C}`, `{"file": PATH}` or `{"core": true}`.
- `capabilities`: `listed` (the drop's `rain.yml`; empty for a standard drop), `granted` (what this drop's `rain.yml` grants it, or null), `standard`; null for files and the prelude.
- `errors.first`: `{"code", "file", "line", "col", "message"}`.
- `tokens`: the section in full, as in its header. A collapsed section has no `declarations`; with its docs cut, every `doc` is null.
- A declaration's `kind`: `constant`, `alias`, `function`, `struct`, `class`, `enum`, `interface`, `module`; a member's: `include`, `variant`, `getter`, `setter`, `property`, `new`, `method`, `class_method`, `abstract_method`. Types have `members`. `doc` is the first paragraph of the doc comment (lines joined with `\n`), or null. `file` is relative to the declaring drop's folder (`std/NAME/...` for the standard library); `line` is 1-based.

## Output rules

Deterministic: no hash-map order, timestamps or absolute paths. Paths are relative to the drop's folder, so the output is the same from any directory; the standard library is `std/NAME`; dependencies are named.
