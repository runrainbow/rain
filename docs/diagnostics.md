# Diagnostics

Every diagnostic has a stable code, a span (except the few with no source location, like an unreadable file), a fix where one exists, and a `rain explain` entry. Codes live in `crates/diagnostics/src/codes.rs`, explanations in `crates/diagnostics/explain/<CODE>.md`; a unit test fails if either is missing.

## Code ranges

Codes are never reused or renumbered.

| Range | Area | From |
| --- | --- | --- |
| E00xx | Driver: files, command-line input, formatter | M0 |
| E01xx | Lexing and parsing | M1 |
| E02xx | Naming conventions (E020x), files, requires and drops (E021x) | M1 |
| E03xx | Ownership, borrowing, moves | M4 |
| E04xx | Name resolution and types | M2 |
| E05xx | Generics, interfaces, pattern matching, flow typing | M6 |
| E06xx | Classes, method kinds (`!`, `?`, `into_`), derives | M7 |
| E07xx | Concurrency, `Send`/`Sync`, arenas | M8–M9 |
| E08xx | Drops and `rain.yml` | M0 |
| E09xx | Capabilities, `unsafe`, C interop | M5 (C interop), M9 (capabilities) |
| Lxxxx | Lints (warnings) | M6 |
| Rxxxx | Runtime panics | M3 |

Types that can't be laid out are E04xx too: E0422, a struct or enum that holds itself inline (reported once per cycle, at the first type of it declared, with the fields on the cycle as secondary locations), and E0423, generic code that would need instances without end (a type's fields, found by the checker; a function's calls, found while lowering once an instance's type arguments nest over 64 deep or hold over 4,096 types).

Contract clauses (SPEC §3, "Contracts") have E0517 (a clause that may change a value, reported at the clause with the change as a secondary location), E0518 (`old` misused), E0519 (an override adding `expects` where its parent takes anything), E0520 (a clause where it can't go) and E0912 (a clause that reaches a capability, at the call); a clause that's false at run time is R0115.

A `case` guard that may change the value the `case` matches is E0511, reported at the guard with the change and the subject as secondary locations (SPEC §6).

`@[Derive(Clone)]` on a struct with `finalize` is E0607, at the derive's name (SPEC §1.9).

Drops that require each other in a cycle through `rain.yml` are E0810, at the dependency that closes the cycle, with the path from the checked drop in the message (`app -> b -> c -> b`; SPEC §13). A dependency that lists the main drop gets it too (it was E0809, "another folder is already the drop").

Syntax errors: a file reports at most one hard syntax error (E0101, E0106), since later ones are usually consequences of it; problems the parser can step over (E0107, E0108, a missing space before `:`) are all reported. When a file has several E01xx errors, only the first is marked `root_cause`.

E0301 ("use of moved value") and E0901 ("drop uses a capability it wasn't granted") are the codes most programs meet first.

Lints are warnings: checking still succeeds. L0001 (a file never required), L0002 (an unnamed boolean argument), L0003 (an arena used once), L0004 (a public declaration without a doc example), L0005 (a method hiding a drop function), L0008 (a type hiding an `os`-layer core type in its drop, SPEC §3), L0007 (a minus before a method call on a number literal, below), L0009 (a method without a return type whose last line is a value it drops, with a fix that writes the return type), L0010 (a `.clone` the code checks and behaves the same without, with a fix that takes it out; below), and L0006: a template's `<%= x %>` where HTML escaping doesn't protect it (inside `<script>` or `<style>`, an `on*` or `style` attribute, `srcdoc`, the start of a URL attribute or of a meta refresh's URL, an unquoted attribute value, an attribute or tag name). L0006 is reported at the template's tag; a number, `Bool` or `nil` value, `<%== x %>`, and the helpers that fit the place (`x.safe_url` in a URL, `x.js_escape` inside a quoted JavaScript string, `x.html_escape` in `srcdoc`) aren't flagged.  *Since 2026-11-06:* inside `<script>`, an `on*` attribute or at the start of a URL (meta refresh and `srcset` too) it's the error E0221 instead, with the same message, help and exceptions; L0006 covers the rest. *Since 2026-11-14 (W-3):* in `srcdoc` too.

**L0010, clones that aren't needed**. Found by the ownership checker, not by patterns: each `.clone` in a function that checked cleanly is taken out of a copy of its checked body, and the function is lowered and checked again (`crates/mir/src/clones.rs`), so every rule counts: a variable that isn't used again moves, a parameter that only reads is lent, a name keeps a borrow, and a `String` is copied where it's kept (SPEC §1). A function's clones are tried all together first; when that fails, the ones its errors point at stay (where a value moved, else where the error is) and the rest are tried again, halving a group the errors don't point into. So every warning in one function can be fixed together. It's never given for a copy that's changed (a `mut` argument, the receiver of a `!` method, `<<` or a setter, a field set on it, or anything reached from those), for a type whose `clone` may do more than copy (written by hand outside the standard library, with `finalize`, a generic parameter, an interface, a proc or an abstract class), inside a method that yields, in a contract clause, or for a `.clone` not written as such on one line. It covers the drop being checked and its tests, not dependencies or the standard library; `unneeded_clones: false` in `rain.yml` turns it off (docs/manifest.md). Human output shows five and counts the rest in one line (JSON lists every one): code written before it can have hundreds, which one `rain fix` removes. The fix is automatic. It runs wherever the ownership check does except for programs with type errors, on the functions the check cache didn't keep (docs/check-cache.md): a function with a warning has no record, so it's checked and linted again each time.

L0007 warns when the operand of a unary minus is a method call, or a chain of them, on a number literal: `-1.5.abs` is `-(1.5.abs)` in Rain (as in Rust), not `(-1.5).abs`. It's reported from the minus to the end of the chain. As in clippy's `precedence` lint, a chain of methods that give the same value either way isn't flagged: `sin`, `tan`, `asin`, `atan`, `sinh`, `tanh`, `asinh`, `atanh`, `cbrt`, `erf`, `trunc`, `round`, `round_even`, `round_away`, `ldexp`, `scalbn`, `scalbln`, `to_f32`, `to_f64`, `clone`, and the `Duration` makers (`weeks` .. `nanoseconds`). The fix, which `rain fix` applies, keeps the value: it puts the call in parentheses (`-(1.5.abs)`), as clippy's does; the note offers the other reading (`(-1.5).abs`) for a number meant to be negative, which changes the value, so `rain fix` never writes it.

## Human format

```
error[E0803]: drop name `WeatherApp` isn't snake_case
 --> rain.yml:1:7
  |
1 | name: WeatherApp
  |       ^^^^^^^^^^ must be lowercase letters, digits and single underscores, starting with a letter
  = fix: rename to `weather_app` (rain fix applies this)
```

Printed to stderr, followed by a count line. Secondary locations use `:::` and `-` underlines.

## JSON format (version 1)

`--format=json` prints one JSON object on one line to stdout:

```json
{
  "version": 1,
  "diagnostics": [
    {
      "code": "E0805",
      "severity": "error",
      "message": "unknown capability `nett`",
      "span": {"file": "rain.yml", "start": 41, "end": 45, "line": 3, "col": 16, "end_line": 3, "end_col": 20},
      "label": "did you mean `net`?",
      "secondary": [],
      "notes": ["capabilities are `fs.read`, `fs.write`, `net`, `env`, `exec`, `ffi`"],
      "help": null,
      "fix": {
        "message": "use `net`",
        "applicability": "suggestion",
        "edits": [{"span": {"file": "rain.yml", "start": 41, "end": 45, "line": 3, "col": 16, "end_line": 3, "end_col": 20}, "replacement": "net"}]
      },
      "root_cause": true
    }
  ],
  "summary": {"errors": 1, "warnings": 0, "panics": 0}
}
```

- `severity`: `error`, `warning`, or `panic` for a runtime panic reported by `rain run` (on stderr, since stdout belongs to the program). A panic's notes give the values involved (`values: prices = 9223372036854775807, quantity = 2`) and the call stack, innermost first (`in `total` at app.rn:2:3`). A panic inside a `finalize` points at where the value was dropped, with a label saying why (`` `f` is dropped here, as `work` ends``: the function's `end` or the `return` that left; `the old value of `f` is dropped here`: an assignment; or a temporary at the end of its statement), and a secondary location where the variable was created (decided 2026-10-23, to give agents both the path and the value to fix; the wording may change, the code and JSON shape won't).
- `span`: `null` only when there is no source location. `start`/`end` are byte offsets (end exclusive); `line`/`col` are 1-based, columns count Unicode characters; `end_col` is exclusive. `file` is relative to the working directory, as given on the command line.
- `fix.applicability`: `auto` means `rain fix` applies it; `suggestion` means it is probably right but needs a decision. An edit with an empty span inserts.
- `root_cause`: `false` when this error follows from another reported error. From M2 the compiler suppresses most such errors and orders the rest by cause.
- Ownership errors (E03xx) come from checking the lowered program, so a program with type or name errors usually has none reported. When every such error is inside function definitions whose signatures, and every field's and constant's type, are sound, the other functions are still lowered and their ownership checked (the failing ones left out), and those errors follow the type errors, in span order, so one `rain check` or `rain fix` pass sees both.
- Fields are only added within a version; any change that would break a reader bumps `version`.

## Exit codes

| Code | Meaning |
| --- | --- |
| 0 | Success (warnings allowed) |
| 1 | The input has errors |
| 2 | Usage error, unknown explain code, or a command not implemented yet |
