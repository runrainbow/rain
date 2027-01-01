# How it's put together

`front.rn` holds what both halves need: which bytes separate, where a part
ends, and `PathFront`, what a path starts with (drive, share or device, then the
separators of the root).

## Paths

A `Path` is its text as given and its kind. Nothing is taken apart until asked
for, and each question is one pass over the bytes.

**`normalize`** (`normal.rn`) keeps a list of the byte ranges that stay. A
`..` takes the last one off, or stays if there is none and the path has no
root. The text is then written once, so a path of any length is linear. Paths
that are already in shape are recognised first and copied.

The text that's left can start with something Windows reads as a place: a
drive, `\\`, `\??\`. Then `.\` goes in front. `join`, `sibling`, `relative_to`
and `to_windows` guard the same way.

**Case**, for Windows paths, folds a letter only if its lowercase leads back to
it, so the Kelvin sign isn't a `k`. Two paths of different kinds are ordered by
text, then POSIX first, which makes it one order.

## Patterns

**Without braces** (`glob/simple.rn`): one pass, remembering the last `*`
and the last `**/`. When something doesn't fit, the last `*` takes one more
character, or else the last `**/` one more folder. Earlier ones never need
another try, since the later one can take whatever they would. A `[` found to
have no `]` is remembered to the end of its part, so it's looked for once.

**With braces** (`glob/places.rn`): spelling out 4,096 patterns to match
each would cost 4,096 times the time. Instead all are matched at once: for
each token of the pattern, a few bits say in what ways one could stand there.
Each character of the path moves them all on, in one pass over the tokens. The
bits hold where in a `[...]` one is, as braces are spelled out first and a set
may run through several groups. `measure` only counts the alternatives, and
stops counting at a limit.

A test holds this against spelling out and matching one by one, and both
against a slow matcher written straight from the rules.

**`find`** (`glob/walk.rn`) does spell out, at most 4,096 patterns and
16 MiB. They become a tree of steps in which common starts are shared, so each
folder is listed once for all of them. A name is looked at only when a step
wants it; the system is asked what it is only when a `**/` needs to know.
Parts without wildcards are looked up. Each `**/` remembers the folders it
was in by device and inode.

## Choices the brief left open

- `..a` has no extension: a stem is never `.` or `..`.
- Without a working directory `expand` stays relative, and a `~` stays a name
  when the home folder isn't absolute.
- A separator ends a set, as POSIX says, so `[a/b]` is no set.
- `match_name` takes braces, and no name with a separator.
- Where a folder is found by its name and through a link, `follow_symlinks`
  gives its name.

## What it doesn't do

- Windows drops spaces and periods at the end of a name, and knows names like
  `NUL`. `normalize` leaves both.
- A folder can be swapped for a link after `find` looked at it and before it
  lists it. `Os` can't list a folder without following links.
- Every name below a `**/` costs one question to the system, since
  `Os.list_dir` doesn't say what each is. That's most of `find`'s time.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
