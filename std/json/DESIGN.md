# How it's put together

| file | what |
| --- | --- |
| `json.rn` | `parse`, `quote`, `strings` |
| `reader.rn` | `Reader`: the only parser |
| `reader/numbers.rn`, `escapes.rn`, `fault.rn` | reading a number; a string with escapes; why it stopped, and the message for that |
| `builder.rn` | `Builder`: the only writer |
| `builder/escapes.rn`, `numbers.rn` | a string with something to escape; integers and floats |
| `any.rn`, `converters.rn`, `error.rn`, `bytes.rn` | the tree; its values for derived code; `ParseError`; names for bytes |

## One parser

`parse` is a `Reader` that reads a tree (`any!`) and then checks that nothing is left (`done!`). So `Reader` can't take a text that `parse` refuses, or read a value differently: it's the same code. The other way round there are two differences, both asked for: a name with an escape in it, and a value of another kind than asked for, stop a `Reader`.

A `Reader` that stops notes a `Fault` and the byte where it is, and puts its position at the text's end. Every read looks at the next byte first and finds none there, so reads after that give empty values without a check of their own. `parse` turns the fault into a message, and only then counts lines and characters.

Nesting is counted in `start!`, which `start_array!`, `start_object!`, `any!` and `skip!` all go through, so the limit of 512 holds for all four, and for a mix of them.

For derived code that's not enough: a struct in a struct is a call in a call, and with 28 fields 240 levels used up a fiber's 8 MB, which ends the program and can't be caught (found in the attack review; the ported library had the same fault). So from 16 levels on `start!` also asks `Os.stack_low`, true when less than an eighth of the stack is left, and so does the generated `from_json_any`, which reads from the tree. It holds for structs of any size, unlike a smaller limit.

## Numbers read

One pass checks the grammar and gathers the digits as a `UInt64` and a power of ten. With at most 19 digits, below 2^53, and a power within 22, one multiplication or division gives the correctly rounded number (Clinger). The rest goes to `String#to_f64`, which rounds correctly but may not be linear in a long text: a number longer than 800 characters is first cut to 800 significant digits, plus a 1 if anything but zeros was dropped. No number halfway between two Float64s has that many digits, so the 1 says all the rest could. Exponents stop growing at 10^14, past what any text's digits can make up for.

## Strings read

Most have no escape: find the quote, and copy that part of the text. The others are put together in an array of bytes.

## Writing

`Builder` keeps an array of bytes with room at its end, and how much of it is used. A string is first looked over whole, without a branch per byte, which the compiler turns into vector code. Is it ASCII with nothing to escape, it's copied as it is; else it's written byte by byte. A character outside ASCII only needs a closer look after the bytes C2 and E2.

Integers are written digit by digit from the end. A float with at most six decimals, from 0.0001 to a thousand million, is written from an integer: if `scaled / 1000000` rounds to the number, `scaled`'s digits are a decimal of at most 15 digits that reads back as it. No other such decimal does, so it's the shortest: the same as `Float64#to_s` writes, which does all others. Two properties and the 248,964 numbers in `SOURCES.md` check that they agree.

`to_pretty_json` indents no further after 32 levels: else 1 MB of small numbers 510 levels deep became 537 MB of spaces.

## The tree

`==` looks up each member of one object in the other, so order doesn't count and it's linear. `dig` and `[]` walk down lent values and copy only what they return. `brief` cuts a value in a message after its first 100 characters.

Inside `enum Any` the names of its variants hide `String`, `Array` and `Bool`, so the file has private names for those types (`Text`, `List`, ...).

## Left open by the brief

- `raw!` counts as a value: a comma goes before it where one is due.
- `time!` writes whole seconds, as `Time#to_rfc3339` does.
- An unterminated string's error is at the quote it begins with, a bad escape's at its backslash, a number that's too large at its first character.
- A byte order mark is refused, as any other character would be.
- `as_f32` of a number beyond `Float32` is infinity, as `to_f32` gives.
- `clone`, `==` and writing go one call deeper per level, so a tree a program builds itself many thousand levels deep ends in Rain's panic for deep recursion. One that was parsed can't be so deep.

## Speed

Functions are only inlined within a source file, and the compiler cuts a file of more than 600 statements (of its middle form) into parts that count as files of their own. That's why the scanning of `reader.rn` is in one file and what's rare in others. `bench/` times what `PART.md` has targets for; `bench/src/item.rn` is written by hand as `@[Derive(Json)]` would.

---

`BRIEF2.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared2` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
