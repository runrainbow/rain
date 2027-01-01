# Design

| File | Holds |
| --- | --- |
| `severity.rn` | `Severity`, and `reaches?`, the one place that decides whether a severity passes a level |
| `value.rn`, `metadata.rn` | What an entry's data may hold. `clone` and `==` are derived |
| `entry.rn` | `Entry`, `short_format`, and `render`, which makes the line from an entry's parts |
| `one_line.rn` | Escaping and quoting |
| `backend.rn` | `Backend`, `Target` |
| `builder.rn` | `Builder`, `Binding`, `ConfigError` |
| `log.rn` | The logger |

## Escaping

A character is risky on its own, whatever stands beside it, so escaping a whole line gives the same text as escaping each of its parts. `render` therefore joins the parts first and checks once. No part can be forgotten, and there's one pass over the bytes. The error's text is checked apart, because the line break before it is ours. That second line starts with `  error: `: the text is a stranger's as often as not, and unindented it read as an entry of its own (found in the attack review).

The pass looks each byte up in a table of the bytes a risky character can start with. If there's none, the line is returned as it is. If there's one (a dash or an Arabic letter may share it), a second pass decodes at those bytes only, and copies nothing unless it finds a risky character. Both passes go forward only.

Text in a value is already quoted as Rain writes it, so an escape character there shows as `\e`, not `\u001B`. A name with more than letters, digits, `_`, `-` and `.` is quoted too, or `x: 1, user` would read as two. U+2028 and U+2029, which `String#inspect` leaves alone, are caught by the check of the line.

Error texts and `ConfigError` go through the same function. A format given as a block gets the entry as it was logged and has to escape for itself; its comment says so.

## Speed

- **Streams make no entry.** A logger whose stream uses `short_format` hands its parts to `render` as they are, borrowed. It knows by the format's handle: every backend made without a block shares one, `SHORT`. Memory, a broadcast and a block's format get an `Entry`, which owns copies.
- **The line is one string**, started from the time's text, written with its line ending by one call.
- **Below the level** a call compares two numbers. Three things keep it at that: a missing `data` lends one empty constant instead of making an empty hash (15 ns); the block forms leave with an early `return`, which skips the clean-up of the block's temporaries (2 ns); and what follows is in a method of its own, so little is copied to each call.

## Lines stay whole

The system splits a write to a pipe that's longer than some thousand bytes, and pieces of a long message between other threads' lines read as entries of their own. So a file's handle is borrowed for writing during `print`, and the runtime has a lock for standard error, as it had for standard output. Standard output is buffered; entries of `Warn` and above are flushed, so that a program that's killed leaves them.

## Broadcasts

- `write` goes through a copy of the targets, so a format that appends to the broadcast, or waits, holds nothing.
- `append` looks whether an entry could come back, and then puts the target in or panics, under one lock for all broadcasts: two threads appending two broadcasts to each other could else both find nothing. (Putting it in first and taking it out again also closes that, but entries logged in between went round the circle.) The search looks at each broadcast once. It compares handles, since they have no hash, so it takes the square of the number of broadcasts.

## Choices the brief left open

- `Backend.stdout.same?(Backend.stdout)` is true: same descriptor, same format. In a builder, two rules with `Backend.stdout` then write a line once. Two files are never the same, and neither are two formats given as blocks.
- A level given to `write` also goes to the targets of a broadcast inside a broadcast.
- `enabled?` asks a broadcast's targets, so a block doesn't run for an entry that no target takes.
- `with_level` acts as `level=` does on the copy, so it counts for a broadcast too.
- A level's text in the environment isn't trimmed: `" info"` is a `ConfigError`. Letter case is ASCII's.
- `unbind!` removes every rule that's the same.
- An empty pattern (`"a,,b"`) is a rule for the logger without a name.
- `as_nil`, `as_bool` and `as_i` say `expected a Nil`, `a Bool`, `an Int`.
