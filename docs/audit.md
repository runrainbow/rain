# `rain audit`

`rain audit [PATH]` lists, for the drop and each dependency, the capabilities its `rain.yml` lists, where its code uses each one and what it grants, with every `unsafe` block and C import (SPEC §12, §16; docs/manifest.md). `--format=json` gives the same as JSON (`"version": 1`).

## Contract clauses

It also lists each contract clause the drop's code has (SPEC §3, "Contracts"), in source order, as `proved` or `checked`:

```
  contracts: 3 clauses: 1 proved, 2 checked while running
    checked: expects amount >= 0 at bank.rn:2:3
    checked: expects amount <= balance at bank.rn:3:3
    proved: ensures result >= 0 at bank.rn:4:3
```

- **proved**: the compiler shows the clause always holds, so builds leave its check out. The analysis is the one the backend uses (`crates/mir/src/proven.rs`).
- **checked**: it's checked while running, and panics (R0115) when it's false. A `dev` clause is checked only in dev builds, and is listed as `dev ensures ...`.

A clause is often checked in several places: at each return, in each copy of generic code, and in each method that inherits it. It's `proved` only when all of them are; builds still leave out the ones that are. A clause in generic code the program never uses is listed as checked. A release build keeps every check, proved ones too, in a function with a summing loop it speeds up (docs/native.md).

In JSON, each drop's `contracts` has `clauses` (how many), `release` (`checked`, or `dev-only` for `contracts: release: dev-only`), `proved` and `checked` (how many of each), and `list`:

```json
{"kind": "ensures", "clause": "result >= 0", "file": "bank.rn", "line": 4, "col": 3, "dev": false, "status": "proved"}
```

## `rain audit --copies`

Every place the compiler copies a `String` (or a constant) because the code keeps it while it's only lent, or keeps it and uses the variable again (SPEC §1.12). These copies aren't written in the code, so this is how to find one in a hot loop. A `.clone` that's written isn't listed, nor are the standard library's.

```
$ rain audit --copies words.rn
words.rn:3:36: `w` is copied
words.rn:7:20: `n`, captured here, is copied
2 automatic copies (written `.clone`s aren't listed)
```

`--format=json` gives `{"version": 1, "count": 2, "copies": [{"file", "line", "col", "text", "captured"}]}`; `captured` is the name of the variable a proc or a detached fiber captures there, or null.

## `rain audit --panics`

Every place a request can still panic, with the chain of calls that reaches it, so an agent can fix them before an attacker finds them. A handler's panic is a 500 and the server goes on (SPEC §7), but a request that can panic is still a bug, and one a hostile client can repeat.

```
$ rain audit --panics server.rn
handler `Shop.page` (proc at server.rn:32:27): 14 places can panic (9 in the program's code, 5 in standard library calls)
  server.rn:9:43: integer overflow (R0101) in `Int64#*`, `Int64#-`
    via `Shop.page` (server.rn:32:53) > `Shop.offset` (server.rn:28:28)
  server.rn:14:13: index out of range (R0107) in `Array#[]`
    via `Shop.page` (server.rn:32:53)
  server.rn:27:13: `Int64#succ` (standard library) can panic inside: integer overflow (R0101)
    via `Shop.page` (server.rn:32:53)
  ...
main: 3 places can panic (1 in the program's code, 2 in standard library calls)
  ...
3 checks left out: the compiler proves they can't fail
```

(tests/fixtures/audit_panics has this program and its whole report, as text and JSON.)

**Roots.** Each request handler: a proc (or an interface's method) whose parameters include an `Http::Request`, or a struct holding one (Reflect's `Request`), written outside the standard library and made before serving, that is, by code `main` reaches without running a handler. That's `Http::Server`'s handler, a WebSocket handler, and Reflect's pages, actions and server functions. A proc made inside a handler (one it calls with `call_catching`) is part of that handler. Two procs that call the same function and can panic at the same places (a production and a dev server's) are one root. Then `main`; a program with no handlers is reported from `main` alone. A proc that only passes the request to one function is named after it.

**The walk** follows what a root can run: calls, fibers (`spawn`, `par_map`, `spawn_detached`), the bodies of the procs and interface values it makes (a proc's body is reached where it's made, not where it's called), constants' initializers and the `finalize` methods of what it drops. Another root isn't walked into.

**What's listed:** each MIR statement the backend gives a panic path, with its code:

| Code | Kind | From |
| --- | --- | --- |
| R0101 | integer overflow | `+`, `-`, `*`, unary `-`, `**`, `MIN // -1` |
| R0103 | division by zero | `//`, `%`, `/` on integers |
| R0104 | invalid number operation | a conversion that may not fit (`to_i8`), a float to an integer, `<=>` on floats (NaN), a negative exponent, `String#*` |
| R0106 | assertion failed | `assert`, `assert_eq` |
| R0107 | index out of range | `Array#[]`, `[]=`, `insert!`, `swap!`, `delete_at!`, `resize!`, `String#[]` |
| R0108 | missing key | `Hash#[]` |
| R0109, R0114 | already borrowed, poisoned | `Shared#borrow`/`borrow_mut`; `Lock#acquire` (R0114) |
| R0112 | panic called | `panic` |
| R0115 | contract broken | `expects`, `ensures`, `invariant` |

Stack overflow (R0105) and deadlock (R0110) aren't listed: any call can overflow the stack, and a deadlock isn't one statement's. A check the compiler proves can't fail (`crates/mir/src/proven.rs`, the analysis the backend uses to leave its code out) isn't listed; each root says how many it left out, and the last line how many in all.

**The standard library** is one entry at the call the program wrote: `` `Int64#succ` (standard library) can panic inside: integer overflow (R0101) ``, with the kinds of panic its code can reach behind that call (only its checks the compiler can't prove). The program's own code the library calls back (a `finalize`, a generic's method) is walked as the program's, its chain going `through` the library function. Code the program gets from the library's text (a default argument's value) belongs to the program's statement it's for. Dependencies that aren't standard are listed in full: they're code the program's authors can read and fix.

**Known limits.** The analysis that leaves checks out looks at one function at a time and follows locals and struct fields: a range checked in another function (`page = req.int("page", 1..1000)`, then `(page - 1) * per`) isn't known, and neither is the size of an array narrowed from a union (`items = try load(db)`, then `items.each`, whose inlined `self[i]` is listed at the call). Such entries can't fire; the code before them shows why.

**Order** is fixed: roots by where they're written, `main` last; within a root, places by file, line and column. Each place is listed once per root, with the shortest chain of calls to it (calls in statement order).

### JSON (`--format=json`, version 1)

```json
{
  "version": 1,
  "left_out": 3,
  "roots": [
    {
      "kind": "handler",
      "name": "Shop.page",
      "file": "server.rn", "line": 32, "col": 27,
      "also": [],
      "count": 14,
      "left_out": 3,
      "panics": [
        {
          "file": "server.rn", "line": 9, "col": 43,
          "codes": ["R0101"],
          "kinds": ["integer overflow"],
          "ops": ["Int64#*", "Int64#-"],
          "std": null,
          "chain": [
            {"function": "Shop.page", "file": "server.rn", "line": 32, "col": 53, "through": null},
            {"function": "Shop.offset", "file": "server.rn", "line": 28, "col": 28, "through": null}
          ]
        }
      ]
    }
  ]
}
```

- `kind`: `handler` or `main`; `name`: the function a handler calls (null for a proc that does more), `"main"` for `main`; `file`, `line`, `col`: where the proc is written; `also`: other procs merged into it.
- Each of `panics`: where (`file`, `line`, `col`), the `codes` and their `kinds` (sorted by code), the operations (`ops`, for the program's own checks) or the standard library function called (`std`), and the `chain` of calls from the root: each callee, where it's called, and the standard library function it's called `through` (or null).
