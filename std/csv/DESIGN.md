# Design

## Layers

- `Lexer` (`lexer.rn`) holds the text, or the piece last read from an `Io`, and the problem that stopped it, if any. Inside it a private `Cursor` finds the cells.
- `Parser` (`parser.rn`) asks the lexer for whole rows.
- `Csv` (`csv.rn`) adds the current row, headers and `strip`. The functions `parse`, `each_row` and the rest use a `Parser` directly.
- `Builder` (`builder.rn`) writes, and shares only the default characters, the line end bytes and `lead_byte` with the reader.

Tokens aren't what rows are made of. The cursor adds cells straight to the row's array, and `next_token!` asks the same cursor to stop after one cell. So there's one set of reading rules, and a row doesn't pay for tokens.

## Finding the end of a cell

Only four bytes can matter: the first byte of the separator, the first of the quote, `\n` and `\r`. `each_mark` finds them eight bytes at a time, and the cursor decides at each what it means. The bytes between are never looked at one by one.

A separator or quote outside ASCII is found by its first byte, and then the whole character is compared, because others can begin with the same byte.

The text is held twice, as a `String` to cut cells from and as an array of bytes to search. Both are faster at their half, and the copy costs about 0.2 ms for 7.7 MB. It does mean that reading a `String` takes twice its size.

A cell in one run is cut from the text once. One with doubled quotes, or one that crosses pieces, is collected in `@kept`, each part copied once. That keeps huge cells and millions of quotes linear.

## Pieces of an `Io`

At the end of a piece the unfinished cell's part moves to `@kept`, and the next piece starts clean. Two things wait for the next piece: a quote that may be the first of two, and the bytes of a character that isn't whole yet. Whatever size the pieces come in, a byte is copied a fixed number of times. Memory is one row and one piece.

A `\r` ends its row at once, without waiting to see whether a `\n` follows. If one does, it's skipped when the next row starts. A row is therefore handed over as soon as its line end has been read.

## The limit on a row

Over an `Io` a row's text may have `max_row` bytes, 16 MiB unless asked otherwise. Without that, one quote that's never closed makes the rest of a stream one cell.

- The bytes counted are the row's text once it's UTF-8, quotes and separators included, its line end not.
- The cursor checks when it stops, at a row's end or the piece's. An unfinished row is therefore found within one piece (64 KiB) of the limit, and nothing more is read. Checking per cell would cost time in every row and stop no sooner.
- A problem further on in the row than the limit is reported as the limit, one before it as itself. So the answer is the same whatever size the pieces come in.
- The place in the error is the row's start. That may be in a piece let go long before, so its line is kept from then on (`@row_line`).
- The limit is on text, not memory. A cell takes a `String` of its own however short it is, so a row of 16 MiB that is all separators still takes over 400 MB. The documentation says so, and that a lower limit helps.

Text in memory has no limit: whoever has it chose to hold it.

## Lines and columns

Reading doesn't count them. `Place` works them out from the bytes when there's an error, and for each piece of an `Io` before it's let go.

## Writing

One pass over a cell's bytes counts quotes and other marks without branching, so the compiler can do many bytes at once. Most cells are then added whole.

## Choices where the brief was open

- `next!` returns a problem once and then false, so a loop that goes on after a problem ends (asked for after the first version). There's no current row then, as after the last one: `row` panics. `Lexer` and `Parser` keep returning the problem.
- Without headers, `headers` and `indices` are empty and `[]?` is nil.
- With a repeated header, `[]` and `to_h` use its first column. The others are reached with `cell`.
- With headers, a negative index counts from the last header's column, whatever the row's length (asked for after the first version). Where the row is too short it gives `""`, as the same column does by its index from 0; only an index outside the headers gives nil. Without headers it counts from the row's last cell.
- The value of a `Newline` or `Eof` token is `""`.
- The message for a row over the limit is `Row over the limit of N bytes at line L, column 1`. The headers' row has the same limit.
- `rewind!` on a `Lexer` or `Parser` over an `Io` panics too.
- A byte-order mark isn't special: it's part of the first cell, as other characters are.
- `\r\n` inside quotes counts as one line in an error's place.
- Odd choices of characters don't panic. A quote is looked for first, where a cell may start with one, then a separator, then a line end.
- The fields `Lexer.new` and `Csv.new` take differ from the old ones; use `from` and `from_io`.
- With `Quoting::Rfc` a row of one empty cell is written as an empty line, which reads back as a row without cells. `PART.md` says `Rfc` quotes nothing else; `All` keeps the difference.

## Tests

`test/model.rn` is the reading rules written a second time, a character at a time. `test/agreement_test.rn` holds every way of reading to it: whole, by tokens, and in pieces of 1, 2, 3, 5, 8, 13 and 1000 bytes, and over an `Io` with small limits too, on listed cases, generated ones and fuzz input. `test/limits_test.rn` has the inputs made to be slow.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
