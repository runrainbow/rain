# Guarded edits: `rain query show` and `rain edit`

An agent that edits code by replacing exact text fails when the text changed since it read it, or when it recalls it slightly wrong; then it reads the whole file again and retries. `rain edit` edits by definition instead, and only if the definition is still what the agent read (track G of the shared cache plan, 2026-12-15).

```sh
rain query show 'shop|Cart#total/0'            # its text and hash
rain query show --callers tax_for/1 Cart#total # several, and each function's callers
rain edit --def 'Cart#total/0' --old 'sum = 0' --new 'sum = 1'   # a small edit
rain edit --def 'Cart#total/0' --expect HASH < new_total.rn    # the whole definition
```

## `rain query show KEY [--path P]`

One definition's text, from its doc comment (and annotations) to its `end`, and its hash. `KEY` is as `rain query definitions` keys it: `Cart#total/0`, `Cart.new/1`, `tax_for/1`, `Geo::Point`, `LIMIT`, `test "adds tax"` (a `property` or `fuzz` block answers to its own kind or to `test`), with or without the drop (`shop|tax_for/1`). A function's key without its arity (`Cart#total`) works when only one definition answers; otherwise the error lists the ones it could be. An unknown key's error suggests up to five that are close: the same name in another type, with a module in front (`Tls::Socket.client` for `Socket.client/4`) or with `.` for `#`, else a likely typo. `--path` narrows the search to one file, for a key in several (a type reopened in two files).

It looks in the drop's `src/` and `test/`; in a folder without a `src/`, such as Rain's own `std/NAME` with its code beside `test/`, in every `.rn` file there (before, only in `test/`).

It reads the files as they are, without checking: definitions are found with `rain merge`'s splitter (merge.rs), by syntax when the file parses, else by layout (a definition ends at the `end` at its own indentation), so it works while the code doesn't check or parse. `"split": "layout"` says which; `"draft": true` marks a definition that doesn't parse on its own.

JSON: `{version, key, kind, name, file, line, end_line, in, hash, draft, split, text}`; `in` is the type it's in.

### Several keys, and callers

`rain query show KEY KEY... [--callers]` gathers a batch in one call: everything an edit will touch, with the hashes it expects. Several keys, or `--callers`, answer with a list instead:

```json
{
  "version": 1,
  "definitions": [{"key": "tax_for/1", "hash": "...", "text": "...", ...}],
  "callers": {"tax_for/1": [{"key": "total/1", "hash": "...", "text": "...", "depth": 1, ...}]},
  "missing": [{"key": "nope/3", "error": "no definition `nope/3` in the drop's 2 files"}],
  "notes": []
}
```

- `definitions` are as one key gives them, in the order asked, each once (two keys for one definition give it once).
- `callers` (with `--callers`) has, for each function or method among them, its callers (one level, as `rain query callers` lists them) from the definition index as the last check left it, each with its text and hash from the files as they are now, so a signature change and every call site's update go into one `rain edit` batch without reading a file. A caller that's no longer in the files (the index is older than them) comes with `error` instead of its text. With `--path FILE`, callers are still looked for in the whole drop. Types and constants have no callers here; `rain query dependents` lists what names them.
- `missing` lists keys not found; the others still come and the exit status is 0. When none is found it's an error (exit 1).
- `notes` says why callers are missing, e.g. no definition index yet (run `rain check`).

**The hash** is 20 hex characters of the SHA-256 of `text`, so it covers the doc comment too: an edit can't silently undo a doc comment someone changed since. It isn't the index's `text_hash` (which starts at the keyword); take it from `show`, or from the `hash` an edit returns.

## `rain edit`

```sh
rain edit --def KEY --old TEXT --new TEXT [--all]         # a small edit
rain edit --def KEY --expect HASH [--path P] < new.rn     # replace
rain edit --def KEY --expect HASH --remove                # remove
rain edit --edits '[{...}, ...]'                          # a batch
rain edit --batch edits.json                              # a batch from a file (- for stdin)
```

Options: `--no-check` skips the check afterwards; `--fix` applies the fixes the check offers in the same run (below); `--format=json`.

A batch is a list (or `{"edits": [...]}`) of:

| `op` | Fields | Does |
| --- | --- | --- |
| `replace` (default) | `key`, `expect`, `text` | replaces the definition, doc comment to `end`, with `text` (exactly one definition) |
| `replace_in` (default when `old` is given) | `key`, `old`, `new`, `all?`, `expect?` | replaces `old` with `new` inside the definition (below) |
| `remove` | `key`, `expect` | removes it and its doc comment, keeping one blank line between its neighbours |
| `add_after` | `key`, `text`, `expect?` | adds `text` (one or more definitions) after it, at its indentation, after a blank line |
| `add_in` | `key` (a type), `text`, `expect?` | adds `text` at the end of the type, before its `end` |
| `add_to_file` | `file`, `text` | adds `text` at the end of a `.rn` file of the drop, made if it's missing |
| `rename` | `key`, `expect`, `to` | renames a function, method, constant or type to `to` and updates every reference the checker finds (below) |
| `signature` | `key`, `expect`, `params` | changes a function's parameters (add, remove, rename, reorder) and every call of it (below) |
| `move` | `key`, `expect`, `file?`, `into?` | moves a definition to the end of another file, or into a type, with the `require` lines that needs (below) |
| `add_require` | `file`, `require` | adds `require "REQUIRE"` to a `.rn` file of the drop, after its last top-level `require` (or at its top, with a blank line after); nothing when it has it already (`"unchanged": true`) |

`hash`, what `show` calls it, is accepted for `expect`.

**All or nothing.** Every key is found and every `expect` compared first; every new text must parse on its own (and a file that parsed must still parse after the edits); edits mustn't overlap (removing a type and a method in it). Any failure writes nothing. So a signature change and its callers' updates go in one batch.

**A stale hash** is answered with `written: false` and `stale`: each definition that changed, with its current `text`, `hash` and the `expected` one, so the agent makes the edit again against it in one step, without reading the file.

**Indentation and formatting.** The new text may come at any indentation: its shared indentation is removed, it's formatted as `rain fmt` formats it (when it formats on its own), and it's indented to where it goes. Lines inside a multi-line string literal are moved by the same amount, like every other line. A no-op edit (the text `show` gave) leaves the file byte for byte as it was.

**Locks.** Each file an edit touches is locked (a lock file per file in the drop's `.rain/locks/`) from reading it to writing it, so two agents editing in one folder don't interleave; files are written whole, through a file beside them renamed over them. Agents working in different copies of a repository don't share files; `rain merge` joins their work by definition.

**After writing**, the drop is checked as `rain check` checks it (with its cache, so only what changed is checked again), unless `--no-check`.

JSON answer:

```json
{
  "version": 1,
  "written": ["src/shop.rn"],
  "edits": [
    {"op": "replace", "key": "tax_for/1", "new_key": "tax_for/2", "file": "src/shop.rn",
     "line": 1, "end_line": 4, "hash": "68e976fb61c5214ec67a",
     "signature_changed": true, "body_changed": true}
  ],
  "callers": {"tax_for/1": [{"key": "shop|total/1", "name": "total", "kind": "def", "file": "src/shop.rn", "span": {...}, "depth": 1}]},
  "check": {"errors": 0, "warnings": 0, "diagnostics": []}
}
```

- `check.not_checked` names files written that the check didn't read, and `check.why` says why: files nothing requires, files in `test/` (`rain test` checks them), and everything in a folder without a `rain.yml` or in Rain's own `std/`, where there's no program to check and `errors` is left out. `--path FILE.rn` for a file that isn't a drop's checks it as a program of its own, as `rain check FILE.rn` does.
- `hash` is the new definition's hash: the `expect` for the next edit of it.
- `signature_changed` (its header, or its key) and `body_changed` (replace only) compare the old and new definition's hashes as `rain merge` computes them. `contract_changed` (replace only) says its contract clauses changed (SPEC §3, "Contracts"): callers must still meet its `expects`, and may rely only on the `ensures` left. An edit that changes only clauses isn't a body change, nor is one that changes only comments (the hashes leave them out, docs/index.md). `contracts` lists the clauses the definition has now (a type's `invariant`s), when it has any.
- `callers` lists the callers of each function or method replaced or removed, from the definition index as the last check left it (before this edit), so a signature change that breaks them still lists them. It's left out when there's no index yet.
- `fixes`: the fixes the check offers that `rain fix` applies (its "rain fix applies this"), as edits ready to send back as they are (`rain edit --edits` with `fixes.edits`, or the MCP `edit` tool with them as `edits`), below.
- `fixed` (with `--fix`): the fixes applied, `{code, fix, file, line}` each.
- Refused: `{"version": 1, "written": false, "error", "stale"?, "missing"?, "unmatched"?}`.

### Small edits

`rain edit --def KEY --old TEXT --new TEXT`, or `{"key": KEY, "old": TEXT, "new": TEXT}` in a batch (op `replace_in`), replaces a few words or lines of one definition without sending the rest:

- `old` is matched exactly, in the definition's text as `show` gives it (its doc comment too), and must be there once. `--all` (`"all": true`) replaces each. A type's key reaches everything inside it.
- No hash is needed: `old` is what the definition is expected to hold. One that's given is still compared.
- When `old` isn't there, or is there more than once, nothing is written and `unmatched` has the definition's current `text` and `hash`, `found` (how many) and `found_on_lines`.
- Several may change one definition in one batch (repeat `--old` and `--new`), as long as they don't overlap. All match the text as it was before the batch.
- The new text goes in exactly as given. A file that was formatted before is formatted after; one that wasn't isn't touched around the edit.
- The definition must still parse and still be one definition, unless it didn't parse before, so half-typed code can be fixed this way.

### Renames

`rain rename OLD NEW` is the short way, with no JSON and no hash (added 2026-12-28 with type renames):

```
$ rain rename Environment SymbolEnvironment
renamed `Environment` to `SymbolEnvironment`: 41 references updated, 6 files changed
  not updated: src/scope.rn:12:8 (in a comment)
  not updated: src/scope.rn:90:11 (in a string)
check: 0 errors, 0 warnings
```

OLD is a key as `rain query show` takes it (`Cart`, `Geo::Point`, `Cart#total`, `tax_for`, `LIMIT`); NEW is the new name, or the key with its last name changed (`Geo::Dot`). `--path`, `--no-check` and `--format=json` are `rain edit`'s, and so is the answer. The hash is taken by the command itself: nothing was read before it that could be stale.

As an edit in a batch:

`{"op": "rename", "key": "tax_for/1", "expect": HASH, "to": "tax_on"}` renames the definition and every reference to it, in one all-or-nothing batch with the rest of the edits:

- References are what the checker resolves to that function (by its id) or constant, in the drop's `src/` and `test/` files: never a text search, so another `total` elsewhere, a local variable of the same name or a word in a comment isn't touched. The drop is checked first (with its tests, without the cache); a drop that doesn't check is refused, since its references can't be trusted.
- In each call, the name's token is found where the call writes it: after the receiver and `.` (`cart.total`), at the start (`total(x)`), after a path and `.` (`Shop.tax_for(1)`, `Cart.new`), also inside a string's `#{...}`.
- A method overriding another, or overridden (through parent classes and included modules), is renamed with it: dispatch treats them as one method. One that overrides a method of another drop (the standard library's `to_s`) is refused.
- `to` is the new name only (`tax_on`, `MAX_ITEMS`), not a key; a definition already there by that name (same owner and arity) is refused. Operators, setters, generated methods (constructors, getters) and an enum's members can't be renamed yet.
- The answer's edit has `new_key`, its `hash`, `references` (how many were updated), `also_renamed` (the overriding methods) and `not_updated`: places it didn't change, each `{file, line, col, in}`, `in` being `comment`, `string`, `` doc example, which `rain test` runs ``, `file the checker doesn't read` (a file nothing requires), `another drop`, or a call the checker found that isn't written with its name (an operator, a `for` loop). Drops that depend on this one aren't searched: rename there too, or keep the old name as a wrapper.
- The check afterwards shows anything left. A batch of only renames lists the check's errors; warnings, which were there before, are counted in `warnings` but not listed.

**Types** (structs, classes, modules, enums, libs and aliases; 2026-12-28). The checker records which declaration each type name in the source means as it resolves it (`rain_hir::Names`), so the rename covers every declaration of the type (reopened ones too), annotations (`Environment?`, `Array(Environment)`, unions, aliases, fields), `.new` and class methods, paths through it (`Environment::Slot`), parents and `include`s, `case ... in`, casts, generic arguments, `#{...}` and ECR templates' code. Everything else called the same stays: another namespace's type, an enum member, a type parameter.

- A type declared in several places is one type: `expect` is the hash of any of its declarations.
- The file keeps its name, and methods, variables and other types named after the type keep theirs.
- The drop's main type (`struct Shop` in the drop `shop`) and the drop's namespace share a name: `Shop::Till` and `Shop.open` still name the drop and stay; other drops' (and `test/`'s) `Shop.new` becomes `Shop::Store.new`.
- Refused, with where: a name taken in the same namespace or by a core type, a type parameter called that, and a name that would change meaning: code inside the type's namespace that uses the new name for something further out, or a use of the type from inside a namespace with something of its own by the new name. A check afterwards may not notice those.

### Signature changes

```json
{"op": "signature", "key": "tax_for/2", "expect": "HASH", "params": [
  {"name": "price", "from": "amount"},
  {"name": "rate"},
  {"name": "round", "type": "Bool", "value": "false", "values": {"main/0": "true"}}
]}
```

`params` is the new parameter list, in order:

- `{"name": N}` keeps the parameter N; `{"name": N, "from": OLD}` keeps OLD, renamed to N (in the header, in the body and its contract clauses, by the checker's locals, and in labeled arguments at the call sites).
- A name it didn't have is new: it needs `type`, and a `default` (written into the header; calls leave it out) or a `value` for every call site, or `values` per caller (the caller's key, as `show --callers` gives it), or both (`values` first, then `value`, then the default).
- An old parameter left out is removed, with its argument at every call (the answer's `removed` names them). Its uses in the body aren't: change the body first with a `replace` (in an earlier edit; one batch can't touch a definition twice), or after, with the hash the answer gives.
- Changing an existing parameter's type or default is a `replace` of the definition.

Every call the checker finds (in `src/` and `test/`, also inside another call's arguments, inside `#{...}` and recursive calls) gets its arguments rewritten:

- Positional where it stays safe: the arguments in the new order, as long as each is there; after one left to its default, the rest are named (`tax_for(amount, round: false)`); a labeled argument stays labeled (renamed with its parameter). A new `true`/`false` is named, as L0002 asks.
- Reordered parameters are passed by name, in the order the call wrote them, so they're still evaluated in that order (`scale(2, 3)` becomes `scale(x: 2, by: 3)` after `[by, x]`).
- A call without parentheses keeps its form; one without arguments gets `(...)` when it now needs some.

Not yet: methods that override or are overridden (change each with a replace), splat parameters, a block's parameters. The answer's edit has `new_key` (its arity may change), `hash`, `references` (calls updated), `removed` and `not_updated` (calls not written with the name), and the check shows anything left.

### Moves

`{"op": "move", "key": "cart_tax/1", "expect": HASH, "file": "src/tax.rn"}` moves the definition, doc comment and all, to the end of `file` (made if missing); `"into": "Cart"` moves it to the end of that type instead (in `file`, when given, else where the type is declared). The moved text is re-indented and formatted.

- A top-level definition (function, type, constant) moves to any file of the drop.
- A method moves only into its own type, declared again (reopened) in another file: its key stays.
- A free function moved into a type becomes its class method (`def self.cart_tax`), and every call the checker finds is qualified: `cart_tax(c)` becomes `Cart.cart_tax(c)`, `Shop.cart_tax(c)` becomes `Shop::Cart.cart_tax(c)` (calls inside it too). This needs the drop to check, as `rename` does.
- Moving a method to another type, or a type or constant into a type (its name would change), is refused.

Then, in the same run, the `require` lines: the file it left and each file that required that file get a `require` of where it went (a file nobody requires isn't loaded, so the checker can't ask for it), the checker's own missing-require fixes (E0216) are added as `add_require` places them, and requires that no longer serve anything are removed: in the file it left, requires of the file it left, and the ones just added, where no definition of the file names anything in the required file (or the required drop), by the definition index the check leaves. A require removed that was needed after all is added back. The answer's `requires` lists `added` and `removed` (`{file, require}` each); the edit has `from_file`, `file`, `new_key` and `hash`. A file left empty stays (L0001 says it's never required).

### Fixes in the answer

When the check after an edit finds problems with an automatic fix (a missing `require`, an unnamed `true`/`false` argument, `push` for `push!`, ...), the answer carries them so the agent doesn't have to run `rain fix` and read files again:

```json
"fixes": {
  "edits": [
    {"op": "add_require", "file": "src/report.rn", "require": "./cart"},
    {"op": "replace", "key": "main/0", "expect": "4b1d...", "text": "def main\n  puts greet(loud: true)\nend"}
  ],
  "from": [{"code": "E0216", "fix": "add `require \"./cart\"`", "file": "src/report.rn", "line": 1}],
  "other": [{"code": "E0802", "fix": "add `edition: \"2026\"`", "file": "rain.yml", "line": 2}]
}
```

- `edits` has one `replace` per definition the fixes change (all of that definition's fixes at once, against its hash now) and one `add_require` per missing require, so the list is one batch.
- `from` lists the fixes they come from. Fixes that overlap one already taken wait for the next check, as in `rain fix`; so may a fix that only shows once another is in.
- `other` lists automatic fixes that aren't edits by definition (in `rain.yml`, or in a file's text between definitions); `rain edit --fix` or `rain fix` applies them.
- Only fixes in the drop's own files; `fixes` is left out when there are none.

`rain edit --fix` (MCP `fix: true`) applies them in the same run, as `rain fix` does: fix, check again, up to ten rounds, all automatic fixes in the drop's files (also `other`). The answer then lists them in `fixed`, the edits' hashes are the definitions' after the fixes, and `check` is the last check's. `--fix` can't go with `--no-check`.

Exit status: 0 when written and the check has no errors; 1 when nothing was written or the check has errors.

## Counting use

Whether agents edit by definition is counted where it happens: each `rain query show` and `rain edit` adds to the drop's `.rain/edit-usage.json`:

```json
{
  "edit": {"calls": 4, "from_mcp": 4, "ops": {"rename": 1, "replace": 3}, "written": 3, "stale": 1,
           "refused": 0, "check_failed": 0, "fixes_offered": 1, "with_fix": 0},
  "files": {"src/shop.rn": 3},
  "show": {"calls": 6, "from_mcp": 6, "keys": 9, "with_callers": 2, "not_found": 0},
  "version": 1
}
```

Counts only, keys sorted: no times, no text, nothing sent anywhere. `from_mcp` counts calls that came through `rain mcp` (it sets `RAIN_EDIT_VIA=mcp` for the commands it runs); `files` counts the edits that wrote each file. A folder without `rain.yml` isn't counted; `RAIN_EDIT_USAGE=0` turns counting off. `.rain/` is in Rain's `.gitignore` (and `rain new`'s), so it isn't committed.

## For agents

Editing by definition is the way agents are told to change Rain code:

- `rain mcp` offers `show` and `edit` beside `query` and `check` (docs/mcp.md); `edit` needs `--allow-writes`. Its instructions say to change Rain code by definition: `show` what will change (with `callers: true` for a signature change), then one `edit` with the hashes, redo a stale edit from the `stale` text, send back `fixes` (or `fix: true`), and read or edit whole files only for what has no key. The `edit` tool's description starts "The way to change Rain code".
- The `AGENTS.md` that `rain new` writes has an "Editing" section with the same steps for the CLI.
