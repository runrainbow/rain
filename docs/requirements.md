# Requirement changes: `rain query requirements`

An agent can make checks pass by deleting or loosening them. `rain query requirements OLD [NEW]` says which of a drop's requirements a change removed or weakened, so a code host can hold such a change for a person.

```sh
rain query requirements ../base .          # what this copy did to the base's requirements
rain query requirements OLD NEW --check    # exit 1 when any was removed or weakened
rain query requirements OLD NEW --format=json
```

`OLD` and `NEW` are two copies of one drop (folders; `NEW` defaults to the current drop), such as the code before and after a change. Both are read as text and parsed, never checked, so it works on code that doesn't check, and quickly.

## What a requirement is

- **`test`, `property` and `fuzz` blocks** in the drop's `src/` and `test/` files, keyed `test "name"` (a second one with the same name gets `~2`). Their checks are every call of a function whose name starts with `assert` (`assert`, `assert_eq`, `assert_ne`, a helper such as `assert_close`), anywhere in the block, and a property's last expression (its value must be `true`) unless it's an assertion already.
- **Contracts** (SPEC §3, "Contracts"): each definition's clauses, a method's `expects` and `ensures` and a type's `invariant`s, one requirement per definition keyed by its key (`Account#withdraw!/1`, `Account` for its invariants), each clause a check; and, for a drop that has clauses, its setting (`contracts: release:` in `rain.yml`), keyed `rain.yml`. Each definition is parsed on its own, so in a file that doesn't parse the others still compare.
- **Doc examples**: the ` ```rain ` blocks in the doc comments of public declarations, the ones `rain test` runs (a private declaration's aren't run, so they don't count). One requirement per declaration, keyed by the declaration's key (`Cart#total/0`), holding how many blocks it has and their `# =>` lines.

## What counts

| Change | When | Held |
| --- | --- | --- |
| `removed` | A test is gone (and isn't renamed), a declaration has no doc examples left, or a definition no clauses | yes |
| `weakened` | A test lost an assertion, or an assertion now expects another value (`assert_eq(total(100), 110)` to `111`, matched by its first argument); a declaration has fewer doc example blocks, or a `# =>` line was removed or expects another value; a contract clause was removed or changed (whether a change loosens a clause can't be told from its text, so a person looks), or newly marked `dev` (release builds leave it out); the drop's clauses switched to `contracts: release: dev-only` | yes |
| `unreadable` | In a file that doesn't parse now, a test that doesn't parse on its own either (the file is split by layout, as `rain merge` splits it, so its other tests still compare) | yes |
| `renamed` | A test gone under one name and one of the same kind with the same body under another | no |
| `added` | New | no |
| `changed` | Changed, but every old check is still there (code around the checks, assertions added, a doc comment reworded, an example's other lines, a clause added) | no |
| `reformatted` | Only whitespace changed | no |

An assertion moved to another test counts as removed from the first: requirements are compared one by one. A test that still has its assertions but no longer reaches the code it did (from the definition index) isn't caught yet; that needs both versions' indexes and may come later.

## JSON

```json
{
  "version": 1, "format": "rain-requirements", "held": true,
  "counts": {"removed": 0, "weakened": 1, "unreadable": 0, "renamed": 0, "added": 0, "changed": 0, "reformatted": 0},
  "requirements": {"before": 73, "after": 73},
  "changes": [
    {"kind": "test", "key": "test \"errors have a line and column\"", "file": "test/parser_test.rn", "line": 76,
     "change": "weakened", "why": ["assertion removed: `assert_eq(v.line, 2)`"], "before": "...", "after": "..."}
  ]
}
```

`before` and `after` (the requirement's text) come with `removed` (only `before`) and `weakened`; `renamed` has `was`, the old key. Locations are the new copy's, except for `removed`.
