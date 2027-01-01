# Design

## `levenshtein`

`Strip` is up to 64 rows of one column of the distance table, as bits, and a step to the next column.

- **Short ASCII** (the shorter text up to 64 characters): one strip, with a table of 128 words on the stack for the characters' rows. Nothing is allocated.
- **Everything else:** characters become small numbers (ASCII its own code, others numbered as they appear in the shorter text, one number for all it doesn't have), and strips of 64 rows go over the longer text one after another. Between two strips only the change at each column is kept. So memory grows with the lengths, never with their product, even if every character is different.
- **Within a limit:** each strip covers only the columns within reach of the diagonal, and if the whole row under a strip is above the limit, the work ends. `distance` is the same code with a limit that never cuts.

`Finder#test!` first compares lengths, using bytes (a character is 1 to 4), so a huge name is dropped without being read. Then the characters are counted, then the band. The limit is the smaller of `limit` and one less than the best so far. The target's length is counted once and kept.

What stays slow: a target and a name that are both huge and about as long. The work is then their length times the limit, over 64. The caller decides what a name may be; `distance`'s comment says so.
