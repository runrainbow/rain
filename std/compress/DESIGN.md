# How compress is put together

## Layers

1. `lib.rn` has zlib and C's memory calls. `bytes.rn` has numbers in bytes and CRC-32.
2. `Inflater` and `Deflater` each own one `z_stream` in C's memory. zlib keeps that address, so it can't be a Rain value that moves. `finalize` ends the stream and frees it.
3. `Intake` is what has been read from an `Io` and not used. `Unpacker` runs an intake through an inflater, and knows the formats: gzip's header, trailer and next member. It's a loop over four places, so a million members take no stack.
4. On top of those: `Output` and `whole.rn` for data in memory, `Feed` for the readers, `Packer` for the writers. `Deflate`, `Zlib` and `Gzip` are thin and differ in `Wrapping`. gzip's header and trailer are made and read here, not by zlib, because the header is part of the interface.
5. `zip/` uses the same unpacker, bare, for entries.

## Copies

zlib works on Rain's arrays directly for the length of a call. Only an array that may be changed can be lent to C, and a caller's input is only lent for reading, so input is copied: compressing copies 64 KB at a time, into memory that's in the cache; decompressing copies the compressed bytes once. Output isn't copied for data in memory. A reader copies out of its window, since the bytes also have to stay for `unread`.

`inflate` is always told to finish. A stream that ends in the call then needs no 32 KB window, and one that doesn't goes on as usual.

A reader's window grows from 4 KB to 64 KB, and the full one before it is kept, so at least the last 64 KB can be given back. Reads from the `Io` below grow from 512 bytes to 64 KB, so a small stream inside a large `Io` doesn't read much that has to be given back.

## Limits

An output array starts at a size that follows from the *input's* size, at most 8 times it, and doubles. A claimed size (gzip's trailer, a zip header) can make it smaller, never larger. The array may have one byte more than the limit: if that's filled, the data is over it.

After an error a reader repeats it, since nothing says where to go on. Bytes that came before the error are given first.

## Zip: what's refused, and when

Programs disagree about archives whose parts contradict each other, and that's used to show a checker other files than the program after it sees. So nothing is guessed.

When an archive is opened (`ending.rn`, `directory.rn`):

- The end record is searched from the back; its comment has to end the archive.
- The directory has to end exactly where the end record (or Zip64's) begins. Some programs allow a gap and count back from the end; two ways of finding it are one too many.
- A Zip64 record has to end exactly where its locator begins. Its fields count only where the plain ones are at their maximum; the others have to be equal.
- The headers fill the directory, and are as many as it says.
- Every entry, as far as the directory describes it, lies before the next one by offset, or before the directory. The offsets are sorted, unless they are already. Local extra fields and descriptors aren't known yet, so `read` gets the same bound and can't go past it.

When an entry is read (`file.rn`, `contents.rn`): encryption, method and sizes first, then the local header against the directory, the data, its size, its CRC, and the descriptor. One entry that can't be read doesn't stop the others.

Bytes between entries or before the first aren't refused: self-extracting archives have them, and finding them all would take reading every local header when opening. `Zip::Reader` refuses them, as it can't tell them from damage.

`Zip::Reader` only knows the local headers. It ends at the first signature of the directory; an entry has to come before that one, and an empty archive is an end record alone. After an error it repeats that error, except where the next entry can still be found: an unsupported method, encryption, or a size over the limit, with a known compressed size.

A descriptor has 4- or 8-byte sizes and perhaps a signature, and nothing says which. They're told apart by what they hold: the CRC and sizes are known by then. For an empty entry the two look alike at first, but only the larger is followed by zeros.

## Zip: writing

An entry is compressed before its header is written, so its sizes are in the header even in an `Io` that can't seek, and Zip64 is used just where it's needed. With `descriptor: true` they're written after the data all the same. A Zip64 local header has both sizes, the directory's only what doesn't fit.

Everything that can be wrong with an entry is checked before its first byte is written. After the `Io` fails, the archive has a hole, and every call is that error.

A comment that contains an end record's signature is refused, since readers that search from the back could take it for one. A Zip64 field in `extra` is dropped; it describes the archive the entry came from.

One deflater is reused for all entries (`deflateReset`), which saves most of the cost of a small one.

## Speed

`bench/` does what `PART.md`'s table does. With zlib alone, timed from Python on the same data, taking 4.10 to 4.17 ms to compress and 0.346 to 0.351 ms to decompress the log, this takes 4.10 to 4.25 and 0.354 to 0.359. What's left to win is in zlib.

Tried and not kept: a smaller window and less memory for small input (1 µs of 6, for a second set of rules), larger windows in the readers (2 to 5 %), and keeping inflaters for later (making one takes 37 ns).

---

`BRIEF3.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared3` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
