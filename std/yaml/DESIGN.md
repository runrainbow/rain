# How it's put together

    text -> Reader -> Any -> converters -> structs
    structs -> Builder -> text
    Any     -> Builder -> text

There are no tokens or events in between: the reader makes the tree as it goes, and the builder writes bytes as calls come.

| file | what's in it |
| --- | --- |
| `yaml.rn` | `parse`, `parse_all`, `dump`, `scalar_text`, `resolve` |
| `any.rn`, `error.rn`, `converters.rn`, `message.rn` | the values, the error, what derived code calls, how messages show a value |
| `scalar.rn`, `scalar/` | what a plain scalar is: words, numbers, times |
| `reader.rn` | documents and directives |
| `reader/places.rn` | going on to the next thing, stopping, an error's place, odd characters |
| `reader/properties.rn`, `anchors.rn`, `members.rn` | anchors and tags; aliases and how much is copied; a mapping's members and merges |
| `reader/scalars.rn`, `quoted.rn`, `block_scalar.rn` | the ways to write a scalar |
| `reader/block.rn`, `flow.rn` | collections in block and in flow style |
| `builder.rn`, `builder/` | layout; bytes, numbers and times, strings |

## Reading

**One place.** `@at` only goes forward. `next!` goes past white space, breaks and comments to the next thing, and notes whether a line break or a tab came on the way (`@broke`, `@tab`). Indentation is `@at - @line`, nothing is counted or kept for it.

**Errors.** `stop!` notes the first thing that's wrong and puts `@at` at the text's end. Every loop then finds nothing more and ends, so the methods that read needn't return unions. Line and column are counted only then.

**Keys.** Whether `a: 1` begins a mapping shows only at the colon. The scalar is read first, without working out what it stands for, and then there's a colon on its line or there isn't. Nothing looks ahead, so a line of a megabyte is read once however many collections it's in.

**Text that's as it is stays where it is.** A `Scalar` is two places in the text. A string is made only when it's kept, or when lines are folded or an escape is in it.

**Characters.** The text is looked through once for control characters, without a branch for each byte. DEL, U+0080 to U+009F and such are allowed in quotes, as in JSON, and nowhere else: `@odd` is the next one, moved on by each quoted scalar it's in, and still there at the end if it was somewhere else.

**Copies.** An anchor keeps the value's size and depth. What a copy costs is added up *before* it's made, for the anchor itself (what it keeps is a copy), for each alias and for each merge. A node is a value or a key, and 64 bytes of text are another. A merge from an alias counts twice, since it's copied twice. Merges written inside each other count too: 500 of them around 20,000 keys would otherwise copy ten million. An alias also adds its depth to where it stands, so 512 holds for the tree and not only for the text.

**An anchor in its own value** is unknown because its name is taken out of the table when it's read and put in when the value is complete.

**Merges** are kept beside the mapping's own members, each with how many came before it, and joined at the end: only then is it known which keys the mapping has itself.

**Tags.** A tag is only ever compared with six names. A `%TAG` prefix longer than any of them is not even joined to the tag; one of a megabyte used 100,000 times would be 100 GB of copying.

**Depth.** Everything that goes deeper goes through `enter!`, which counts to 512 and past 16 also asks how much stack is left. Clone, `==`, `inspect` and writing are as deep as the tree, and fit in a fiber's stack.

## Numbers

Digits are added up in an integer while they fit. Digits that make a number up to 2^53 and a power of ten up to 22 give the nearest float with one multiplication or division; the rest goes to `String#to_f64`, with at most 800 digits: the ones after that only decide whether it's more than a half, for which a `1` at the end does. An exponent stops growing at a size that's zero or infinity whatever the digits are.

## Writing

A collection isn't begun when `start_...!` is called, but when its first entry comes: only then is it known whether it's `[]` or lines. `Level` has what that takes: the column, whether nothing's in it yet, and whether its first entry goes on its `-`'s line.

**From 32 levels on it's in flow style**, on one line. In block style each line has as many spaces as it's deep, so a list of small numbers 500 deep would be a thousand times its size. `PART.md` doesn't say so; hardly anyone writes 32 levels, and it reads back as the same.

**Strings** are plain if `resolve` makes them a string, no other reader is likely to make them something else, and nothing in them means something. The first look is at all bytes without a branch; most strings end there. A few that wouldn't need quotes get them (`-a`, `:a`, `1,000`).

## Where the specification or the brief left a choice

- A closing bracket may be at its key's column. The specification wants one space more, but many files have it so.
- A key may be longer than the specification's 1,024 characters: nothing here needs that limit.
- A tag for a scalar on a collection, an undefined handle, a second anchor or tag, and either on an alias are errors.
- `~: a` has the key `~`, as it's written; only a key that isn't there is the empty one. An alias as a key gives the scalar as it was written, `0x10` and not `16`.
- `1.` is a float and `08` a string.
- `--- a: 1` and `--- - a` are errors, as in the specification; `--- &a` and then a mapping on the next line is fine.
- An unfinished quoted scalar is reported where it began, an unfinished collection where the text ends.
- A time whose offset has seconds is written in UTC, as YAML can't say it. The moment is the same.

---

`BRIEF3.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared3` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
