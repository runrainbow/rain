# Design

Three drops, each in its own folder: `uuid`, `file_utils_next`, `math_next`.

## UUID

**A value of two numbers.** `high` and `low` hold the bytes with the first on top, so comparing the numbers in turn compares the bytes in order, and `==`, `hash` and `<=>` are the derived ones. `stamped` sets the version and variant for every way of making an id.

**Reading** (`text.rn`) decides the form by the length in bytes alone: 32, 36, or 45 with the prefix, whose rest is then a 36. Then it goes once over all the bytes with `each_byte`, which checks no index, and shifts each digit into the pair of numbers. A wrong byte only sets a flag looked at in the end; bytes over 127 are wrong like any other. The message is worked out in a second look, only for text that was refused.

**Writing** turns 32 bits into 8 digits at once: the digits are spread to a byte each inside a 64-bit number, and one addition makes letters of those past 9. They go into one array of 36 hyphens, which becomes the string: two allocations.

| Tried | ns |
| --- | --- |
| Writing: one digit at a time into an array | 43 |
| Writing: 8 digits at once (chosen) | 20 |
| Writing: the same, all 36 bytes in one array literal | 15, but 36 lines long |
| Reading: five runs of digits with `byte_at` | 67 |
| Reading: one pass with `each_byte` (chosen) | 25 |

**Random bytes** are drawn for one id at a time, 16 for `v4` and 8 for `v7`, and their number is checked: a short read is a panic, never an id.

**`v7`**: every `Int64` of nanoseconds from 1970 on fits the 48 bits of milliseconds, so only a negative time panics. Ids made in one 4096th of a millisecond sort in any order; the RFC's counters weren't asked for. `time` is nil for an id past the year 9999, which `Time` can't hold.

## File utilities

Commands that only pass a call on are one line. The rest is copying.

**Files are known by device and inode, not by path** (`entry.rn`). So a file is found to be its own destination, or a folder to be inside itself, through links, `..`, hard links and capitals on a disk that ignores them. For a folder, every folder above the destination is compared, on its resolved path. This is done before anything is written. A second check while copying stops if the copy meets its own top folder all the same.

**Two ways to write a file.**

- `cp` writes in place, as a shell does, through a link if the destination is one. If nothing is there it makes the file with "fail if anything exists", so a dangling link someone planted isn't followed. An existing file is cut to size after the copy, not emptied before: even if both names were one file after all, it keeps its contents.
- `cp_r`, `ln_sf` and `mv` between disks make the new thing under a random name beside the destination and rename it into place (`put`). What's there is replaced in one step and never written through. A folder can't be replaced this way by a file or link, which is what keeps `ln_sf` from deleting one. A failed `mv` leaves the source and the destination as they were.

**Folders** are copied from a list, not by recursion, so depth costs no stack. A new folder is open only to its owner until everything is in it; permissions are set at the end, innermost first, so read-only folders can be copied. Files get their permissions before their contents. Set-user-ID and set-group-ID bits are dropped: a copy made by root of someone's set-user-ID file would be root's. A folder's sticky bit stays, since it takes rights away.

**Links swapped in while it runs.** `rm_r` hands over to `Os.remove_tree`, which works through descriptors. For copying, `Os` has only paths, so each step is looked at again after it: the file once it's open, both folders before and after. What was opened stays open, so a swap that lasts is always caught. A swap undone and redone at the right moments isn't. Measured with `real/`, another process exchanging the folder and a link:

| Swaps | Without the checks | With them |
| --- | --- | --- |
| As fast as possible, 10 files a copy | 4931 files from outside in 2006 copies | 75 in 12785 |
| 0.1 ms apart | 5800 in 2856 | 0 in 22448 |
| 1 ms apart | 9591 in 2776 | 0 in 15376 |

Setting permissions and the renaming go by path too, so there's the same gap in a destination others can change: there, files elsewhere can be replaced by ones from the source (3 of 5 attacks of 3,000 copies each did). Closing it takes opening by descriptor without following links (`openat`, `O_NOFOLLOW`), which `Os` doesn't offer; an `Os.copy_tree` beside `Os.remove_tree` would do. The same goes for a pipe swapped in between looking and opening, which would block.

**`rm_r`** judges the path's text, without its end slashes: refused if the last part is empty, `.` or `..`. `link/` means the link, not what it points at.

**Choices the brief left open**

- `mv` doesn't move *into* a folder: the brief says so for `cp`, `cp_r` and the `ln`s only. A file onto a folder is the system's error.
- `cp` of a pipe or device, or onto one, is an error too, not only inside a tree.
- A source without a name (`.`, `..`, `/`, `x/.`) is copied to the destination folder itself.
- A folder already at the destination keeps its permissions.
- After an error `cp_r` leaves what it had copied, as a shell does.
- `mv` between disks keeps permissions but not times, and can't delete the contents of a read-only folder: that's an error, with the copy already in place.
- `mv` between disks compares the names in both folders before it deletes, so what was added meanwhile isn't lost: an error, and both stay.
- In a folder it made itself, `cp_r` takes a name that's already there for two names that are one on that disk (`A` and `a`): an error.
- `ln_sf` onto a link to a folder puts the new link in that folder, as `ln -sf` does.
- Not kept: access lists, macOS's attributes (the quarantine mark too), times, and holes in files, which are written out as zeros.
- `mkdir` and `mkdir_p` make folders with 0o777 less the umask.

## Math

One call each, but for:

- **`isqrt`** takes the float square root, cuts it, and takes 1 off if its square is too big. It's never too small: a perfect square's root comes out exact (its two roundings are less than half the gap between floats at 2**31.5) and rounding keeps order. One multiplication, no loop.
- **`pw2ceil`** fills the bits below the highest one and adds 1.
- **`min`, `max`** use the type's own comparisons. When neither value is first, one is a NaN, the value not equal to itself. The first of two equal values wins.

**When it moves into the core library:** `Float64`'s Bessel methods are private to that drop, so `bessel.rn` reaches them through the core's `Math` here. Delete that file and call `value.bessel_j0`, `value.bessel_jn(int32_order(order))` and so on. A drop can't declare its own `Math` or `RoundingMode` (E0413), so here they're `MathNext` and `MathNext::RoundingMode`; there, `RoundingMode` moves out of the struct.

## Running it

`rain-compiler test` in each drop. `bench/` in each is a program of its own: build it with `rain-compiler build . -o OUT` and run it (`file_utils_next`'s takes a folder that doesn't exist yet). `file_utils_next/real` checks pipes, a second disk and swapped links on the real disk; the numbers above come from its `race` against a Python script that used macOS's `renamex_np` to swap in one step, which Rain can't call; its own `attack` is slower and got nothing past either version. The tests at the end of `copy.rn` are there because they need its private helpers.
