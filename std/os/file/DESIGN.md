# Files and streams of bytes: how it's put together

In `std/os`:

| file | what it holds |
|---|---|
| `io/utf8.rn` | how long a UTF-8 character is, and where one breaks off |
| `io/line_search.rn` | finding the end of a line in bytes that come in pieces |
| `io/window.rn` | `IoWindow`: bytes and a position |
| `io/loan.rn` | bytes lent to a loop that goes through them without the lock |
| `io_module.rn` | `module Io`, everything built from `read_bytes`, `write`, `unread` |
| `io/memory.rn` | `Io::Memory`: an `IoWindow` behind a lock |
| `file/open_file.rn` | `FileOpened`: a descriptor and the window read ahead of it |
| `file.rn` | `struct File`: a path and a shared `FileOpened` |
| `file/info.rn`, `file/paths.rn`, `file/whole.rn` | `File::Info`; calls on paths; whole files, `copy`, `same_content?` |
| `dir.rn` | `struct Dir` |

## Lines

`IoLineSearch` remembers how much of the line it has looked at and how much of
the delimiter that ends with, so when more bytes come nothing is looked at
again. For a delimiter of several bytes the table of Knuth, Morris and Pratt
says where to go on after a mismatch, which keeps `aaaaab` in a long run of
`a` linear. A one-byte delimiter (nearly always `\n`) needs no table and is
found sixteen bytes at a time.

The default `gets` first asks for 256 bytes, then doubles, and gives back
what's past the line with `unread`. It never takes back more than its last
read, since that's all some streams can do. If a read fails in the middle of
a line, the bytes that were read are given back where possible.

## Reading ahead in a `File`

The system's position is ahead of the program's by what's left in the
window. There's one rule: whatever depends on that position, or shows it to
somebody else, first *settles* it, which means seeking back by what's left
and forgetting the window. `write`, `truncate`, the locks, `fd` and closing
do. `pos` only subtracts, and `seek` from the position takes the difference
into account.

- **What can't seek** never settles; the window goes to the next read. Which
  kind a descriptor is shows at the first read, by comparing the position
  before and after: a terminal or device may accept a seek and ignore it.
- **After `fd`** the program (or a child with the descriptor) can use it at
  any time, so each call that read ahead settles before it returns. Such a
  file reads 4 KiB ahead instead of 64.
- **`read_bytes` never reads ahead**, so on a pipe it returns what's there.
- **Threads**: every method holds one `borrow_mut` from beginning to end, and
  nothing in there runs a program's block.
- **Panics**: the one thing that can panic in there is the limit of nested
  calls, which may be met anywhere. That poisons the `Shared`, so dropping
  the `File` clears the poison first and then only closes the descriptor; a
  panic in a `finalize` would end the program.
- **`size`** goes to the end and back, since `Os` has no call for the size of
  an open file, and the path may name another file by now.

`File.each_line(path)` owns the file it reads, so it may go further: it takes
all whole lines of the window as one `String` and cuts the lines out of that.
Checking the UTF-8 once for 64 KiB is cheaper than once a line.

## `each_byte` and `each_char`

A lock for every byte costs 20 to 30 ns. So `File` and `Io::Memory` lend the
loop a copy of the next bytes (16 at first, doubling up to 64 KiB), and it
goes through them without the lock. The stream keeps a handle to the loan.
Whatever needs the position first recalls it, learns how many bytes were
used, and goes on from there; the loop notices and asks the stream again. So
a block that reads, seeks or writes the same stream finds it as if nothing
were borrowed, and so does another thread.

A guard that gives the rest back in its `finalize` would have done for early
leaving, but not for these: a block that asks for `pos` would see the
position after the whole piece. It could also end the program, since a
`finalize` near the limit of nested calls panics. Here nothing has to happen
when a loop is left: the count of what was used is always there to be asked
for.

Two threads decide about a byte without a lock like this. The loop writes
down that it takes the byte, then looks whether the loan was recalled. The
stream recalls, then looks what was taken. An `Atomic` has one order for all
threads, so they can't both miss the other. If both notice, one
`compare_and_set` settles whether the byte still counted. That's a store and
a load for each byte, about 0.4 ns; one `Atomic#add` instead took 2 ns.

A loan that's recalled was a waste, so after one the loop does the next 16
turns without. A block that uses the stream every time is about a fifth
slower than with no loans at all (28 instead of 24 ms for 1.6 million turns
that each read a byte more).

## Copying

`copy` holds 256 KiB. The order of its steps is what makes it safe:

1. Look at `src`, open it, look again. `Os` can't say what is open, only
   what's at a path; the same file before and after is the one that's open.
   Otherwise somebody could get a secret file's bytes with an open file's
   permissions. (A test swaps the link while copying; without this check it
   finds leaks.)
2. Read the first piece. A folder or an unreadable file ends here, and `dst`
   wasn't touched.
3. Open `dst` without emptying it. If it's the same file, there's nothing to
   do. This is why copying onto itself is safe without holding everything.
4. Take away the permissions `src` hasn't got, then write from the start,
   then cut at the end, and only then add permissions.

Something at `dst` that isn't a regular file gets the contents and nothing
else: nobody wants `/dev/null` to change its permissions.

## Names for temporary files

The random part has 48 bits (twelve digits), not 32. The name is only a
guess that's free; who opens it without "only if new" follows whatever was
put there. With 32 bits someone who plants a million names hits one in about
4000 openings, with 48 one in 280 million. It's four characters more, and
`$TMPDIR` on macOS (49), the date, the process id and those twelve still fit
a socket's path. Separators and NUL in the prefix and suffix become `_`, so
a name from outside can't lead out of the folder.

## Making folders

`mkdir_p` tries the whole path first, and goes up only when the system says
something above is missing. "It exists" is fine if it's a folder, whoever
made it, which is all that's needed when several programs make the same path.
Folders above the last get `mode | 0o300`, or `mode` 0o500 would make a
folder nothing can be put in.

## Going back

`Dir.cd` with a block, `open` with a block and the locks use a small struct
with a `finalize`, so they also end when the block returns early or panics.

## Times

Best of several runs on an M-series Mac with other work going on. "Old" is
the library this replaces, measured with `bench/` too.

| | old | new |
|---|---|---|
| `gets`, 1.6 MB file | 16.4 ms | 1.2 ms |
| `gets`, 4 MB of memory | 12.3 ms | 2.0 ms |
| `File.each_line`, 8 MB | 4.1 ms | 1.9 ms |
| write, info, read, delete 800 bytes | 79 µs | 80 µs |
| `copy`, 32 MB over a file | 5.8 ms | 4.1 ms |
| `each_byte`, 1.6 MB file | 0.6 ms | 1.1 ms |
| `each_char`, 1.6 MB file | 542 ms | 5.5 ms |

The same loops, old and new in turns, while the Mac was very busy (about
twice as slow for both):

| | old | new |
|---|---|---|
| `each_byte`, 1.6 MB file | 1.0 ms | 1.4 ms |
| `each_byte`, 1.6 MB of memory | 0.9 ms | 1.6 ms |
| `each_char`, 1.6 MB file | 1030 ms | 7.9 ms |
| `each_char`, 1.6 MB of memory | 159 ms | 7.9 ms |

The old `each_byte` is faster since it doesn't keep the position right for
the block: asked for in each turn, its positions add up to
1,283,274,833,920, where 1 + 2 + ... + 1,600,000 is 1,280,000,800,000, which
is what the new one gives.

With a lock for every byte, `each_byte` on a file took 30 to 50 ms and
`each_char` 46 to 62 ms.

## Not possible with today's `Os`

- An open file's identity, permissions and times (`fstat`, `fchmod`,
  `futimens`): `copy` has a window between opening `dst` and changing its
  permissions by path, and `File#touch`/`utime` go by path.
- Going back to a folder that was renamed (`fchdir`).
- Opening without waiting for a pipe's other side (`O_NONBLOCK`), so
  `touch` and `same_content?` look first, and a pipe put there in between
  makes them wait.

## Tests

`test/` compares `File` with an array and a number under random operations,
in memory and on real files, reads the same bytes through a file, memory and
a slow stream, and tries named pipes, other processes on the same descriptor,
threads, swapped links, odd paths and permissions. Rain's `test` goes wrong
when one drop's tests use both `Process` and this `File`; `system_test.rn`
starts programs through `Os` for that reason.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
