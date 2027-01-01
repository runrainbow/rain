# Design

## Option parser (`option_parser/`)

| file | what's in it |
| --- | --- |
| `option_parser.rn` | the parser: declaring, reading |
| `declared.rn` | a flag, subcommand or separator as declared; finding one by name; its line of help |
| `found.rn` | something read from the arguments, as positions |
| `settings.rn` | what `start!` saves and the end brings back |
| `handler.rn`, `flag_value.rn`, `match.rn`, `parse_error.rn`, `result.rn` | the public types |

**Declaring keeps two strings.** A `Declared` has the forms (`-n NAME--name=NAME`) in one string, the description in another, and numbers that say where the names are. Help lines and `Handler`s are made from it when `flags`, `to_s` or `handlers` is called. So they follow the `summary_width` and `summary_indent` of that moment, not those when the flag was declared.

**Reading has two steps.** `read!` finds the next thing and returns a `Found`: numbers only, nothing copied. `next!` and `parse!` then make a `Match` or an error of it. `parse!` makes nothing for a plain argument, and reads the caller's array in place. `next!` needs its own copy of the arguments, since they outlive the call.

**Letters together** (`-abc`) are looked up all at once. If one isn't declared, the whole argument isn't. Otherwise they wait in `@letters` and are given one by one. Their indexes stay right, since reading only adds declarations or, at a subcommand, which is an argument of its own, takes some away.

**Finding a flag** goes through the declarations from the last to the first, so the later of two counts, and compares sizes before bytes. There's no table: a program has few flags, and making a table would cost more than it saves. The time is proportional to the arguments times the flags the program declares.

**Undeclared flags** are kept as indexes in `args` and reported after the last argument.

**The end brings the declarations back.** New ones are only ever added at the end of the array, so going back means dropping those after the count `start!` noted. A subcommand moves the whole array aside and leaves a shorter copy, once per run, however many subcommands follow. The banner, the width and the indent come back too. When a program leaves a run in the middle and starts another, it starts from what's declared at that moment.

**Error messages** go to a terminal and hold text from anywhere: control characters and those that change the direction of text are escaped, everything else is as written.

### Choices where the description was silent

- Arguments after `--` are only in `rest`; `next!` gives no `Match` for them.
- `stop!` fills `rest` at once, so a program may leave its loop right after it. Letters of an argument already begun are still given.
- An optional value never takes `--` or anything else that starts with a dash, but `-` itself. Taking `--` would let a file named `-x` in `tool -l -- "$file"` be read as a flag; taking an undeclared flag hid mistyped ones. `--level=-5` gives such a value. (Changed in review: the brief had it take all but a flag's exact name.)
- The last of letters together takes the next argument as its value (`-vn NAME`), as POSIX has it. (The brief had it be empty.)
- Only the first argument that isn't a flag can be a subcommand; the brief had any. Else `tool a.txt *` runs `build` where a file is called so.
- An undeclared `--name=value` is reported as `--name=...`: the value may be a password, and errors end up in logs. `option` has it whole.
- `keys` has every name a flag was declared with, also one that a later flag took over.
- `--color[=WHEN]` in a declaration is an optional value, as GNU's help texts write it.

## String scanner (`string_scanner/`)

**The text is decoded once,** to an array of characters, by the first call that may move the scanner (or look for something). That's what `Pattern#match_chars` searches, from any position. Until then the scanner is at the start, and the methods that only look (`peek`, `rest`, `eos?`) answer from the string.

**Text is sliced from the string by bytes.** If every character is one byte, a position is its byte. Otherwise `@run_starts` has the byte where each run of 32 characters starts, and the few characters after that are added up. So `rest`, `peek`, groups and going back cost the same everywhere in the text, for a quarter of a byte per character.

**The last match** is the array of positions the pattern gave. Group names are asked for only when a match has groups, since most of a lexer's patterns have none.

### Choices where the description was silent

- `scan_chars!`, `skip_chars!` and `check_chars!` count as a match: `[0]` is the characters, and a failed one forgets the last match. `peek` doesn't touch it.
- `beginning_of_line?` is false at the end of the text, also when the text is empty.
- `[n]` panics for a group that took no part in the match, as for one that isn't there.
- `rewind!` with a negative count panics with `Index out of range` too.
- `^` and `\A` mean the start of the whole text, since that's how `match_chars` reads them.
- `inspect` shows five characters on each side, `‣` for the position, `…` where text is left out and `"` where the text begins or ends.

## Tests

Each drop has tests by example, the given fuzz test, and a fuzz test against a model: the same rules written again in the plainest way (`test/model_test.rn`), compared step by step on random input.
