# How the three number types are put together

## `big_int`

**A number** is `@small : Int64` and `@limbs : Array(UInt64)`. What fits an `Int64` is in `@small`, and `@limbs` is empty, which allocates nothing. Anything else has its magnitude in `@limbs` (64 bits each, the lowest first, none at the top zero), and `@small` is 1 or -1 for the sign. So each number has exactly one form, `sign`, `zero?` and `negative?` only look at `@small`, and equality and hashing compare fields. Each operation tries the machine word first.

The files, from the bottom up:

| File | What it does |
| --- | --- |
| `limbs.rn` | Loops over limbs: adding, subtracting, one-limb products, shifts, counting bits |
| `rows.rn` | Long multiplication, four rows at once, and squares |
| `multiply.rn` | Products: `rows.rn` below 32 limbs (squares below 48), Karatsuba above |
| `divide.rn` | Quotients: one limb with an inverse, long division below 32 limbs, by halves above |
| `divisors.rn` | `gcd` |
| `combine.rn` | Powers and factorials, as products of numbers of like size |
| `radix.rn` | A magnitude to groups of digits and back |
| `text.rn` | Groups to characters and back, and what's wrong with a text |
| `big_int.rn` | The type: signs, small numbers, limits, two's complement, roots |

**A 128-bit product.** This Rain has no `UInt128`, so `Limbs.wide` makes the product from four halves. LLVM knows the pattern and emits `mul` and `umulh`. It takes a block and isn't a plain function because a method with a block is always compiled into its caller; the plain function stayed a call at every step of the inner loops.

**Carries.** Rain can't say "add with the carry flag", and a loop with a carry has to wait two cycles for each limb. `in_halves!` goes through both halves of an array in the same step, with a carry each, and puts them together at the end. Subtracting turns the bits of one side and adds, so one carry does for a product and a difference together.

**Rows.** Four limbs of one factor at once need the other factor and the result from memory once. What's waiting above the finished limbs is kept in four sums. The same loop does squares: a group of four limbs is multiplied by everything above it, the sum is doubled, and the squares of single limbs are added.

**Karatsuba** takes the differences of the halves, which fit without an extra bit. The end is one pass (`join!`) that writes both middle quarters. Its temporary arrays are passed along and used again.

**Text** is read and written in groups of 19 digits, a limb each. Up to 200 groups are read, and up to 24 written, one at a time; more are split at a power of two of groups. Large powers of ten end in many zero limbs, and `Power` leaves those out of its products and quotients, which took a sixth off the time for writing 50,000 digits.

**`gcd`** does Euclid's steps on the top 64 bits for as long as the two factors stay under 32 bits, then changes both numbers at once. A step whose quotient isn't the best is harmless: any such step keeps the common divisor, as long as neither number goes below zero, and that's what is checked. It takes time that grows with the square of the length, 28 ms for 100,000 digits.

**Too big.** `Number too big` comes from the operands' sizes, before allocating: exactly for `<<` and `*`, by the logarithm for `**`, by Stirling's formula for `factorial`. The last two let through what may be just over, and `of_limbs`, which every result goes through, checks the size itself.

**Thresholds** were measured with `bench/thresholds.py`, which builds the drop with other values and counts cycles. The curves are flat around the ones chosen.

## `big_rational`

One file. Every value is made in lowest terms, and arithmetic uses that: a product divides each numerator by what it shares with the other denominator before multiplying, and a sum can only be shortened by a factor both denominators have (Knuth 4.5.1). `<<` and `>>` only look at factors 2.

`to_f64` takes a quotient of 63 or 64 bits, sets its last bit if anything is left, and rounds that once, to 53 bits or to as many as the smallest floats have there.

## `big_decimal`

It uses only the public interface of the other two.

| File | What it does |
| --- | --- |
| `reader.rn` | Reads a text in one pass: all that can be wrong is known before a number is made |
| `tens.rn` | Powers of ten (the first 130 are made once), dropping digits with rounding, removing zeros |
| `big_decimal.rn` | The type |

**Nothing large is made for nothing.** Comparing first looks at how long the numbers would be: a zero is over 3.3219 bits, so if the shorter scale's number is longer even then, it's the larger one. `Tens.drop` knows that dropping far more digits than there are leaves less than a half. `integer?` counts factors 2 before it divides: `10 ** scale` has `scale` of them. Hashing removes zeros, and there can't be more of those than factors 2 either.

**`div`** works out enough digits with one division. If nothing is left, zeros at the end are removed down to the smallest scale allowed.

## Choices the brief left open

- `from_f64` of a whole float keeps the `.0` its text has: `452.0` is 4520 at 1.
- A `_` with no digit after it: the error names what's there instead (`1_.5`: `'.'`), or the `_` at the end of a text.
- `-0.0` is what a negative decimal or fraction too small for a float becomes, as for floats.
- `round` with a direction away from zero, to far more places than the number has, really needs the power of ten, so past the limit it's `Number too big`.

---

`BRIEF4.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared4` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
