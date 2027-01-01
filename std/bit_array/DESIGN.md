# Design

## `bit_array`

The words, lowest bit first, and the size. Bits past the size are 0 after every method (`clear_past_end!`), so `==`, `hash` and `count` read words.

- **Parts:** `change!` goes through the words that `start, count` touches, with a mask of the bits meant. `fill!`, `toggle!` and `invert!` are that with one operation each.
- **Moving bits:** `word_from(bit)` reads 64 bits from any place, across two words. `[start, count]` and `rotate!` build their result from it. `reverse!` reverses the words, reverses each word, and moves everything down by the unused bits in the same pass.
- **Searching:** `index` skips words without the bit wanted and then counts zeros. For `false` it looks at the inverted word; an unused bit found that way is past the end, which gives nil. `all?`, `any?` and `none?` are searches, so they stop early.
- `popcount` is written in the form LLVM turns into the processor's instruction; `trailing_zeros` and `leading_zeros` are made from it.

Choices: `tally` lists the first bit's value first, as `Array#tally` does. A negative count panics with `negative count of bits: -1`. A range that starts outside panics with `range 4..5 starts outside a bit array of size 3`, as an array's does.

