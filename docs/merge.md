# `rain merge`: merging a file by definition

`rain merge BASE OURS THEIRS` merges three versions of one `.rn` file the way the definition index sees it (docs/index.md): by function, method, type and constant, not by line. It's option B's answer to the one thing the code store trial (option A) did that Git couldn't: several agents adding and changing different definitions of one file at once without conflicts. Code: `crates/driver/src/merge.rs`; tests there and in `crates/driver/tests/merge.rs`.

```bash
rain merge BASE OURS THEIRS            # writes the result into OURS
rain merge BASE OURS THEIRS -o OUT     # or into OUT (`-o -`: stdout)
  -L ours -L base -L theirs            # marker labels, as git merge-file
  --path src/cart.rn                   # the name in messages and the log
  --marker-size 7                      # marker length
  --layout                             # split half-typed versions by indentation
  -q                                   # nothing on stderr
```

Exit status: 0 when the result has no conflicts, 1 when it has, 2 when it couldn't merge (a file it couldn't read, `git` missing for a line merge). On stderr: how it merged (`by definition`, `by definition, split by layout`, `line by line`), which version didn't parse and why, renames it applied, and one line per conflict.

## As Git's merge driver

```bash
echo '*.rn merge=rain' >> .gitattributes
git config merge.rain.name 'rain merge'
git config merge.rain.driver 'rain merge %O %A %B --path %P -q'   # add --layout to split half-typed files
```

Git calls it only when both sides changed the file; it writes the result into `%A` and Git takes exit 0 as clean.

## How it merges

1. **Split.** Each version is parsed. Its definitions are the ones the index lists (functions, methods, class methods, types, enums, `lib`s, constants, tests) plus aliases; a type's (and an enum's) methods and nested types are definitions inside it. A definition's text runs from its doc comment and `@[...]` lines right above it (no blank line between) to its `end`. Everything else is its holder's **own text**: the file's `require`s and top-level statements, a type's header, fields, `include`s, `end`, and the blank lines between definitions.
2. **Match.** Definitions are matched by key, as the index keys them without the drop: `Cart#total/0`, `Cart.new/1`, `tax_for/1`, `Geo::Point`, `LIMIT`, `test "adds"`; a second one with the same key is `~2`. A function whose key is gone on one side, with exactly one new function of the same kind and body hash there (and no other candidate either way), is a **rename**. The body hash is the index's, comments left out (docs/index.md, "Hashes"), so a rename that also edits a comment is still one.
3. **Each definition.** The same text on both sides: that. Changed on one side only: that side's. Changed on both: a **conflict**, unless one side only renamed it (same body and signature hashes), when the other side's text gets the new name; if the renaming side also changed a comment (its doc comment included), the other side's text under the new name is merged with it line by line, so the comment stays, and a clash there is a conflict. Added on both sides with one key: one if the same, a conflict if not. Changed on one side and deleted on the other: a conflict (in its holder, below).
4. **Own text.** Each holder's own text is merged with the code store trial's token merge (`merge3`): tokens are lines of own text and placed definitions, matched by a heaviest common subsequence where a definition weighs 1000, a line 10 and a blank line 1; each side's changes are edits of base tokens; edits apart both apply; two insertions at one place both apply, **ours first**, with the base's blank lines between two definitions, when each is only definitions and blank lines; an insertion inside the other side's deletion slides out of it across blank lines. A result that puts other text or a second definition on a definition's lines isn't taken. One definition placed twice (both sides added it, one in place of a definition it deleted and the other beside that one) is placed once, where it comes first, with its line and one blank line next to it.
5. **One key, two definitions.** When two definitions of a holder end up with one key (one side renamed `b` to `c`, or replaced it with a `c` of the same body, and the other added `c` beside `b`), the same text is placed once; different texts are a conflict (`App#c/0: placed twice, with different texts`), in the first one's place. Before this such a merge placed `c` twice and exited 0; Git's line merge does the same.
6. **Where the token merge can't decide** (both sides changed one line of own text, fields added at one place, a definition changed on one side and deleted on the other), that holder alone is merged line by line (`git merge-file`), with every definition in it already written as merged on all three sides, so the conflict hunks cover only the lines in question. So is a holder whose versions differ in too many lines to match token by token: past about 4,000 by 4,000 tokens between the common start and end (a table of 2^24 cells), since the token match takes time and memory in proportion to their product (100,000 changed lines asked for 40 GB).
7. **Check.** A clean merge of three versions that parsed must parse; if it doesn't, the file is merged line by line instead (never seen in the trial).

Conflicts over one definition look like Git's, around that definition only:

```
<<<<<<< ours
  def total : Int64
    items * 3
  end
=======
  def total : Int64
    items * 4
  end
>>>>>>> theirs
```

Changes to one definition on different lines are still a conflict (as in the store): a line merge inside a definition isn't attempted.

## Versions that don't parse

A half-typed file has no syntax tree, so it can't be split by one. Then:

- **By default**, the whole file is merged line by line by `git merge-file`, exactly what Git does without the driver. The log and stderr say which version didn't parse.
- **With `--layout`**, all three versions are split by indentation instead: a definition starts at a line beginning (after indentation and `private`/`abstract`/`override`) with `def`, `struct`, `class`, `module`, `enum`, `lib`, `alias`, `test "`, `property "`, `fuzz "` or an upper-case `NAME = `, and ends at the next `end` at its own indentation, every line before it deeper (a constant: its deeper lines and a closing bracket). Its key comes from parsing it alone, or its header with an `end` added when it doesn't parse (then it's a draft: never a rename). A definition with no `end` (a half-typed new method) is its header line. On formatted code this split gives the same definitions as the syntax tree: the same keys and texts for 221 of 223 files of std, Reflect and a large command-line program; the two others hold text at column 0 inside a heredoc. When the layout can't be read (a header it can't parse alone), the file is merged line by line.

## Drafts

`rain drafts FILE` names FILE's half-typed definitions: split by layout as `--layout` splits it, a draft is a definition that doesn't parse alone (or has no `end`). With `-o OUT` it writes FILE without them; with `--from REF` each draft is put back as REF has it instead (by key; else by name when exactly one definition of REF has that name and FILE has none of its key, as when a parameter is being added), and a draft REF doesn't have (a new definition still being typed) is left out with its line and one blank line. A file that parses has no drafts and comes back unchanged. A tool can use it to share everything an agent finished but its half-typed definitions.

```bash
rain drafts FILE                       # names the drafts on stderr
rain drafts FILE --from REF -o OUT     # FILE with each draft as REF has it (`-o -`: stdout)
  --path src/cart.rn                   # the name in messages
  -q                                   # nothing on stderr
```

On stderr: `rain drafts: NAME: N`, then one line per draft: `  draft: Cart#total/0 (lines 5-8): put back as the reference has Cart#total/0` or `left out (not in the reference)`. Exit status 0, or 2 when FILE (or REF) can't be read or split by layout.

## The log

`RAIN_MERGE_LOG=FILE` appends one JSON line per merge: `path`, `split` (`syntax`, `layout`, `lines`), `unparsed` (which version and its first error), `conflicts`, `line_merged` (holders merged line by line), `renames`, `hunks`, `ms`. The stress test (tools/merge-stress) reads it.

## Not done

- Keys are syntax-level: a method moved to another type is a deletion and an addition; a type renamed renames every key inside it, so its methods don't match (types aren't renamed); constants and tests aren't renamed either.
- Overloads differing only in parameter types share a key (`~2` by order), as the index's do.
- Fields are own text: two sides adding fields at one place conflict (as in the store).
- No `rain check` on the result (the harness checks every main itself).
