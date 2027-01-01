# Design

## `deque`

Three fields: the slots (`@buf`, an `Array(T?)`), the first element's slot and the size. Element `i` is in slot `start + i`, less the number of slots if that's past the last (`wrap`). A comparison and a subtraction cost as little as a mask, and let the capacity be any number, so `with_capacity(1000)` makes 1,000 slots.

**What always holds:** the `size` slots from the start on hold an element, and every other slot is nil. Every method keeps this whenever code from outside runs (a block, `==`), so a panic there leaves a whole deque. `select!` shows why it matters: elements to keep trade places with those to drop, and the dropped ones, gathered at the end, go when the block has seen everything. Moving elements down over gaps would be a little faster, but a panic would leave holes among them.

**Growing** at least doubles, also for `reserve!`, so reserving one more each time stays linear. New slots go after the last one. If the elements wrap, the ones before the end of the old slots move to the end of the new ones, the last one first, so every step goes into a free slot. It's one rule for every start, size and amount of growth. `test/ring_test.rn` tries them all for rings of up to 7 slots.

**Limit:** more than 2^48 slots panics at once. That is more than any machine holds, and without it `with_capacity(Int64::MAX)` would add nils until memory ran out. A size below it that doesn't fit in memory ends as it does for an `Array`.

**Moving:** `insert!` puts the value in at the nearer end and swaps it into place; `delete_at!` swaps the element to the nearer end. `rotate!` of a full ring only moves the start.

**Reading elements:** every method that reads elements it can't clone goes through `lend`, so there is one place to change when the drop moves to core. It should become

```rain
private(drop) def lend(index : Int64, & : T -> Nil)
  yield self[index]
end
```

because narrowing a `T?` slot to `T` in generic code only works when `T` isn't itself a union:

- `T` nilable: a nil element looks like an empty slot, and `lend` panics.
- `T` a union with a member that isn't copied (`String | Int64`): E0306 where the method is used.
- `T` a union of copy types (`Int64 | Float64`) works with `x.nil?`. With `if x` it doesn't: the compiler then takes a slot holding a number for nil, without an error. That's a bug in Rain, shown by this:

```rain
def show(xs : Array(T?), & : T -> Nil) forall T
  x = xs[0]
  if x
    yield x
  else
    puts "nil?"
  end
end

xs = [] of Int64 | Float64 | Nil
xs << 1
show(xs) { |x| p x } # prints nil?
```

`push!`, `pop!`, `shift!`, `first`, `last`, `rotate!`, `insert!`, `concat!`, `clone` and the like move or clone whole slots, so they work for every `T`.

`hash` adds the size first, so that two deques one after the other hash apart from the same elements split elsewhere.

