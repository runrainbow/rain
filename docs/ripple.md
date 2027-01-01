# `rain ripple`

After a change, `rain ripple` lists every definition that depends on what changed, callers of callers included, **innermost first**, each with **why** it's on the list and **the tests that reach it**. You check items off as you look at them (`--done`); the list is kept, so a later session or another agent in the same folder picks up where you stopped, and an item comes back only when something under it, or the item itself, changes again.

It's a to-do list after an edit. Code stays in `.rn` files and is still referred to by name, so an edit replaces a definition everywhere at the next check, and nothing keeps the old version callable. What `rain ripple` adds is the list of places to look. The code is `crates/driver/src/ripple.rs`; it reads the definition index (docs/index.md).

It helps most with changes that still type-check but change meaning: a function that now returns cents instead of dollars, treats an empty string differently, or can panic where it couldn't. Nothing flags those today; `rain ripple` lists every place that relies on one.

## Use

```
$ rain ripple                         # what's left to review
$ rain ripple --done total_with_tax   # check one off (repeat --done for several)
$ rain ripple --done-all              # check everything off
$ rain ripple --since before.db       # start the list from `rain query snapshot before.db` (or a listing, or an export)
$ rain ripple --format=json           # the same for agents
$ rain ripple --check                 # for CI: exit 1 while items are left
$ rain ripple --export > list.json    # the list's start and marks, for another folder
$ rain ripple --import list.json      # merge them here (`-` reads standard input)
```

`--check` (with any of the others) prints the same output and exits 1 while items are left open, 0 when none are (after the run's own `--done`, so `--check --done-all` exits 0). Errors exit 1 too, with the errors on stderr.

`rain ripple [PATH]` checks the drop first, as `rain check` does (writing its cache and the index), so it needs a program that checks. When it doesn't, it prints the errors and exits 1 without changing the list: a changed signature usually shows up there first, as errors where it's used. Once the errors are fixed, the list has those callers (and theirs).

```
$ rain ripple
since everything was last reviewed: 1 changed, 2 to review, 0 done
changed:
  tax_for  body  src/main.rn:3:1
to review, innermost first (1 next to a change, 1 further out):
  total_with_tax  review      src/main.rn:7:1  uses tax_for
                  tests: test "receipt"
  receipt         review      src/main.rn:9:1  uses total_with_tax
                  tests: test "receipt"
tests to run first: test "tax", test "receipt"
review: something under it changed its body; it still checks, so look at what it relies on (units, edge cases, panics)
check an item off with `rain ripple --done NAME` once you've looked at it
```

## What's on the list

**Changes** (`changed`): the drop's definitions whose body, signature or contract differs from where the list starts (docs/index.md, "Hashes": `body_hash`, `signature_hash` and `contract_hash`), and ones added or removed. A renamed definition with the same body isn't a change (its callers had to be edited, so they're changes themselves); one renamed with a new signature is. A definition removed and one added with the same name and kind (a parameter added, which changes the key from `tax_for/1` to `tax_for/2`) are one change of signature. Tests aren't changes or items: running them is their review.

**Items**: every definition that names a change (calls it, uses the type, reads the constant), now or at the start, then everything that names those, and so on. Each says why:

| `reason` | When | What to do |
| --- | --- | --- |
| `signature` | it names a change whose signature changed (a type whose declaration changed counts; so does a removed definition) | the checker flags uses that no longer fit; look for ones that still check but mean something else (a default that changed, a return type that's now wider) |
| `contract` | it names a change whose contract clauses changed (`expects`, `ensures`, `invariant`; SPEC §3, "Contracts") but not its signature | check its calls still meet what's expected now, and that it doesn't rely on a promise that's gone |
| `review` | it names a change whose body changed, or another item (it's further out) | it still checks: look at what it relies on |
| `dependency` | it names something in a dependency drop that changed, or that reaches a change there | see "Other drops" |

`via` lists the changes and items it names, so the path back to the change is there. An item that was edited itself is `"edited": true` (and is a change too). A recursive function isn't its own item.

**Order**: innermost first. An item comes after every item it names, so you review a caller before its callers (depth 1 names only changes; items that call each other share a depth). Within a depth, by file and position.

**Calls through a parent's method**: a changed method `Square#area` also counts as a change of `Shape#area` (the same method on each type `Square`'s declaration names: its parent, what it includes), so `def area_of(s : Shape) = s.area` is listed. The index only knows that `area_of` names `Shape#area`; this is the approximation it makes, wider than the one `rain test --cached` makes (only types the program can make; docs/testing.md).

**Tests**: per item, the tests whose code reaches it (following what names what from the test, and from a parent's method to the methods that override it), plus those `rain test --cached` recorded it among the inputs of (`test_inputs`, docs/index.md): the drop's own in file order, then others by key. The `test/` folder's drop isn't in the index, so its tests are known only from those records (`calc_test|test "twice"`, with no file or line), and only for tests `--cached` could cache (not ones that reach files, the network and so on, unless `test: cache_outside` lists the kind). `tests` at the top level is every test that reaches a change or an item: run those first (`rain test --cached` runs only the ones whose inputs changed). The text output names the first few of each; the JSON lists them all.

## Review marks

`--done NAME` records that an item was reviewed, at that item's current version (its kind, body and signature hashes) and the versions of the changes under it (directly, or through the items it names). The mark holds while both stay the same:

- something under it changes again (the same change edited further, or a new change under it): it's back on the list;
- the item itself is edited after it was checked off: it's back, as `edited`;
- anything else (an unrelated change elsewhere, a re-run): it stays done.

`NAME` is the name `rain query definitions` gives (`Cart#total`, `tax_for`) or the key, with or without the drop (`tax_for/1`, `shop|tax_for/1`). The text output names overloads by key (`Fs.join/2`, `Fs.join/3`) so they can be told apart; a name that's several open items is an error listing their keys. A name that isn't on the list is an error (exit 1, nothing recorded); one that's done already is a note. `--done` may be repeated, and `--done-all` checks off everything listed; either way they're all recorded or (on an error) none.

**When everything is reviewed** (nothing left open, after `--done` or because nothing depends on what changed), the list **catches up**: its start becomes the code as it is now (`"caught_up": true`). The next change starts a new list from there. The marks of the list that caught up are kept until the next list with items catches up (older ones go): they still say what was reviewed, so an export made afterwards carries them (below), and since a mark holds only for the same item version with the same changes under it, they never check off anything else. That's also how a list is started over: `--done-all`.

## Where the list starts

1. `--since SNAPSHOT`: a snapshot from `rain query snapshot FILE` (or a `rain query definitions --format=json` listing). The list starts there from now on; marks already made are kept (they're tied to versions, so they still hold where they apply).
   `--since EXPORT` (a `rain ripple --export`): the list starts where the exported one did, **put onto the code as it is now**: the definitions that had changed when it was exported start at their versions from before (so they're still listed), and everything else starts as it is now. The export's marks are merged, and `since` in the JSON is the exported list's (`from` and `snapshot`), not the file's. This is how a list survives a sync (below, "Across a sync"): what the workspace changed stays on it, and what the sync brought in doesn't join it. A dependency drop the export has no rows for was the same as the code at the export, so it starts from now without a note.
2. Otherwise the list carries on from where it started: when it last caught up, or the snapshot it was given.
3. The first `rain ripple` in a drop (or after the list was trimmed) starts from **the versions the definition index kept from before each change**: the index keeps, for each definition that changed since the index was made (or since a list last took them), the version it had before (its `previous` table, docs/index.md). So an edit checked with `rain check` or `rain test` before the first `rain ripple` is still listed. If there was no index before this run (deleted, trimmed, `RAIN_INDEX=0` before), nothing earlier is known: the list starts at this check and a note says so.

## Where the list is kept

(Reviewed 2026-11-13 after option B, "files stay the source of truth)

`$RAIN_CACHE_DIR/ripple/HASH/ripple.db`, `HASH` being the index's (the drop's folder). It holds where the list starts (each definition's name, kind, place, hashes and dependencies as they were, and the dependency drops' source hashes, versions and definitions: `start_dep_drops`, `start_dep_definitions`) and the marks. It isn't in the index, which can be deleted and rebuilt from the source at any time: deleting the index leaves the list and its marks as they were. It isn't in the drop either.

`rain cache trim` never removes a list by itself, automatic or not, since it can't be made again; `rain cache trim --git` applies the usual rules to lists too, as to git clones (docs/cache.md). Two `rain ripple`s of one drop take turns (a SQLite write transaction).

Everything in it is keyed by what the definition index gives: definition keys (`shop|tax_for/1`) and hashes. A mark is a key with the item's version (its kind, body and signature hashes) and the versions of the changes under it, so it can't check off anything but that exact review; nothing in it refers to files, lines or a version-control system, so it reads the same however the code got there.

## Across a sync

A list belongs to a folder. When main's changes are brought into it, `rain ripple --export` before the merge and `rain ripple --since EXPORT` after it keep the folder's own changes on the list; what the merge brought in becomes its start. Without this, every change others made would join the list.

## Export and import

The list lives in Rain's cache, per folder. `--export` and `--import` move it between folders and machines: an agent picking up a list in another folder or on another machine imports it, and a list can be split between agents (each checks off its part, the exports are merged). It isn't a file in the drop, which would show in diffs and conflict.

`rain ripple --export` checks the drop and works the list out as `rain ripple` does (checking nothing off unless `--done` is given too), then prints one JSON object instead of the list:

```json
{
  "format": "rain-ripple-export",
  "version": 1,
  "drop": "shop",
  "since": {"from": "review", "snapshot": null},
  "drops": "geo 19b8da5927fee3f5d6a9",
  "start": {"changed": [ ...definition rows, as `rain query definitions --format=json` gives them... ],
            "absent": ["shop|farther/1"]},
  "dep_drops": {"core": "9a38…", "geo": "19b8…"},
  "dep_definitions": [ ...rows of dependency drops whose version at the start isn't today's... ],
  "marks": [{"key": "shop|total_with_tax/1", "item_hash": "…", "under_hash": "…"}],
  "items": [{"key": "shop|total_with_tax/1", "name": "total_with_tax", "done": true}, ...],
  "summary": {"items": 2, "done": 1}
}
```

- **Where the list starts**, as what differs from the code at the time of the export: `start.changed` holds the start's rows that differ from the code then in name, kind, body or signature hash, or what they name (or that the code no longer has; a definition hash that changed only because something under it did counts only for the list's own items), `start.absent` the keys the code has and the start didn't (added since), `drops` the dependency drops' source hashes at the start, `dep_drops` each dependency drop's version at the start, and `dep_definitions` the start's rows of the dependency drops whose version then wasn't today's. So an export is small: about the size of what changed.
- **Marks** are keyed by the item's key and its version (`item_hash`: its kind, body and signature hashes) and the changes under it (`under_hash`), as `--done` records them (above).
- `items` and `summary` say what was on the list and what was done when it was exported (for a summary such as `7 of 9 reviewed`); `--import` ignores them.

`rain ripple --import FILE` (`-` for standard input) checks the drop, then:

- **merges the marks** (each one once: importing the same export again changes nothing). A mark holds only where the item and what's under it are the same versions, so one whose item changed since stays open;
- if the folder has **no list yet, or nothing on its list**, the list starts where the exported one did: this folder's code, with the export's start rows put back (and, first, the versions the index kept from before this folder's own edits, as a first `rain ripple` does). Otherwise its start is kept and only marks are merged;
- then lists, as `rain ripple` does (`--done`, `--check`, `--format=json`, and `--export` apply after the import).

Its notes say how many marks were new and which start the list has. The export has to be of the same drop (by name).

**Safety.** An export may come from another machine, so `--import` reads at most 32 MiB, refuses another `format` or `version` (this compiler reads version 1), checks every field (keys, names and hashes are strings of at most 4,096 bytes without tabs, newlines or NULs) and writes nothing unless all of it is good; it never panics (a property test feeds it damaged and random input, `ripple::tests`). A crafted export can only claim marks or a start: the worst it does is check items off or put items on the list, which `--done-all` and `--since` undo.

**Limits.** The start travels as rows of definitions, not as a point in a repository's history: imported into a folder whose code differs from the exporter's (more than the export's own changes), what differs in this folder and isn't among the export's rows counts as already there at the start (not listed). That's what `--since EXPORT` after a sync relies on.

## Other drops

A change inside a **dependency drop** (a path or git dependency, a standard drop such as `http`, or the core library) is followed **definition by definition**. The index keeps every dependency drop's definitions with their body and signature hashes and what each names (docs/index.md, "Dependency drops"), and the list keeps them as they were at its start. When a drop's version changes, `rain ripple` compares the two: the definitions whose body or signature changed (or that were added or removed) are its changes, then every definition of the dependency drops that names one of them, directly or not (a public function whose private helper changed; a function of a drop between, when a drop two levels down changed). Everything here that names one of those is an item (`dependency`), then what names those (`review`). A dependency edit that changes no definition (a comment between definitions, a compiler build whose standard library is the same) lists nothing.

```
$ rain ripple
since everything was last reviewed: 1 changed, 2 to review, 0 done
changed:
  in drop `geo`:
    dist/1  body  src/geo.rn:3:1
to review, innermost first (1 next to a change, 1 further out):
  far    dependency  src/main.rn:3:1  uses dist/1 (geo)
  label  review      src/main.rn:7:1  uses far
```

`near`, which calls `Geo.close`, isn't listed: `close` didn't change and names nothing that did.

A list with no start for a dependency drop (one started before Rain kept dependency drops' definitions, on the `ripple` branch before 2026-11-10's follow-ups, or imported from an export without that drop's rows) starts that drop from now: nothing is listed for it this time, and when its source changed since the list's start a note says changes there until now aren't listed; later changes are listed definition by definition. A dependency added since the start needs no note: the code that uses it changed and is listed. A snapshot (`--since`) from `rain query snapshot` has them; a JSON listing doesn't (a note says changes inside dependency drops aren't listed).

## JSON

```json
{
  "version": 1,
  "format": "rain-ripple",
  "drop": "shop",
  "since": {"from": "review", "snapshot": null, "started": false},
  "notes": [],
  "changed": [
    {"key": "shop|tax_for/1", "name": "tax_for", "kind": "def", "file": "src/main.rn",
     "span": {"line": 3, "col": 1, "end_line": 5, "end_col": 4}, "change": "body"}
  ],
  "drops_changed": [],
  "items": [
    {"key": "shop|receipt/1", "name": "receipt", "kind": "def", "file": "src/main.rn",
     "span": {"line": 9, "col": 1, "end_line": 9, "end_col": 63},
     "reason": "review", "depth": 2, "edited": false,
     "via": [{"key": "shop|total_with_tax/1", "name": "total_with_tax"}],
     "tests": [{"key": "shop|test \"receipt\"", "name": "test \"receipt\"", "file": "src/main.rn", "line": 19}]}
  ],
  "done": [ ... the same shape as items ... ],
  "tests": [ ... every test that reaches a change or an item ... ],
  "caught_up": false
}
```

- `since.from`: `index` (started from the versions the index kept), `snapshot` (with `snapshot`, the path as given), or `review` (from when it last caught up); `started` is true when this run started the list.
- `change`: `body`, `signature`, `signature and body`, `added` or `removed`.
- `items` are the open ones, innermost first; `done` the checked-off ones, in the same order.
- With `--done` or `--done-all`, `checked_off` lists what this run checked off (`{"key", "name"}`).
- `drops_changed`: each dependency drop with a changed definition, `{"drop": NAME, "changed": [...]}`, its changed definitions in the shape of `changed` (`file` relative to that drop's folder).
- `via` names a dependency drop's definition as `{"key", "name", "drop"}` (one that changed, or reaches a change).

Object keys may come in any order; a later version may add fields.

## Limits

- It says where to look, not whether the code is right. An item that still checks may be fine; the list is the places that rely on what changed.
- Calls through a parent's or an included module's method are approximated as above; a call through a proc or a value whose type the index doesn't name isn't followed.
- The old version doesn't stay callable: an edit replaces a definition everywhere at the next check (that would need code stored by hash, option A, being tried separately).
- It needs a clean check, and the definition index (`RAIN_INDEX=0` turns both off: `rain ripple` then says so and exits 1).
- The index doesn't hold the `test/` folder's drop, aliases, a `lib` block's C functions or top-level statements (docs/index.md), so they're never items, and tests in `test/` are listed only from `rain test --cached`'s records (run it once to have them).
- A comment inside a body is no change: the body hash leaves comments out (docs/index.md, "Hashes"). A list started with an earlier compiler keeps its start's old hashes, so the first `rain ripple` after the upgrade lists definitions that hold comments as changed once; check them off, or start a new list with `--since`.
