# Design

Three parts that share an error type (`CryptoError`) and little else.

| File | What's in it |
| --- | --- |
| `bcrypt.rn` | `Bcrypt`: arguments and their checks, bcrypt's base64, the hash as text |
| `password.rn` | `Bcrypt::Password`: reading a stored hash and checking a password against it |
| `eksblowfish.rn` | Blowfish with bcrypt's slow key setup (private) |
| `subtle.rn` | `Subtle`: comparison in constant time |
| `pkcs5.rn` | `Pkcs5`: PBKDF2 through OpenSSL |
| `secret.rn` | `Secret`: bytes wiped when dropped (private) |
| `error.rn`, `lib.rn`, `blowfish_tables.rn`, `aes_gcm.rn` | given; `lib.rn` has two more functions, `ERR_set_mark` and `ERR_pop_to_mark` |

The author's small programs for speed and for key wiping aren't here: `bench/std/secrets.rn` and `tests/run-pass/crypto/key_wipe.rn` do that.

## bcrypt

**One way in.** `hash_secret`, `from_salt` and `from_password` end in the same few lines, and those and `from_bytes` in the same check (`refusal`: cost, then salt, then password) and the same computation (`compute`). So an argument can't be checked on one path and missed on another. `Password.verify` goes that way too, and a refusal there is `false`.

**The size of a password** is a count of 64 bits from start to end, never narrowed: the mistake behind OpenBSD's `$2b$`. Over 72 bytes it's refused, before anything is copied. The zero byte is added to every password but one of exactly 72.

**Bytes over 127** are `UInt8` until they're a `UInt32`, so there is no sign to extend (CVE-2011-2483). `$2x$` hashes are refused, not tried.

**Zero bytes.** They count, as the brief says, unlike in C libraries, which stop there. bcrypt itself repeats the key, so "a\0a" and "a" are the same password to it. An attacker gains nothing: to use it he must know the shorter password. The docs say it and a test pins it down.

**The tables.** 18 subkeys and four boxes, each an array of its own. Measured at a cost of 10: one array of 1,024 for the boxes 48 ms, `StaticArray`s 48, four arrays 41. In one array the compiler computes an address of its own for each lookup (`add`, then `ldr`), and that lies on the path everything waits for; with four, the index goes into the load. Keeping a block as two `UInt32` rather than packed into a `UInt64` took it from 41 to 38.

That's as fast as this processor (M5) does it: a round is a chain of byte, load, add, xor, add, xor, which measures as 10 cycles, and 16 of them 1.07 million times are 38 ms. The compiled rounds have no check in them, since the sizes are tested once per block and an index is a byte. No `unsafe` was needed.

**What timing tells.** The lookups' addresses depend on the key, as in every bcrypt: somebody who shares the processor's cache might learn something of a password being hashed. The algorithm allows no other way at this speed.

**Text.** `parse` finds the three `$` first (and that there's no fourth), then checks version, cost, sizes and alphabet in the order the brief gives. No step looks at the text more than once, so refusing costs its length. Sizes are counted in characters: `é` among 53 is one wrong character, not one too many. No error has any of the text in it.

`Password` keeps salt and digest as text (for the getters, and `to_s` as it was read) and as bytes. So `verify` has nothing left to decode that could fail, and it compares 23 bytes with 23. Bits left over in the last character of salt or digest are ignored, as `decode` does; nothing else can differ and still verify.

`decode` compares `count` with the text's size before it computes anything with it, so no count can overflow. It reads all the text, also past the bytes asked for: a wrong character anywhere is nil.

## Wiping

What's wiped: the password's bytes with their zero byte, the key as words, the subkeys and boxes; both copies in `Subtle.constant_time_compare`; PBKDF2's copy of the secret, and its key when OpenSSL fails. Arrays that hold any of it are made at their full size, because one that grows leaves the old memory behind.

`Eksblowfish` and `Secret` do it in `finalize`, so a panic wipes too. There's a catch: a `finalize` that runs out of call depth (10,000) ends the whole program instead of the request. So a value with one is only made after another call from the same function has shown that there's room (the check of the arguments, or making the key's words). `test/deep_test.rn` tries each depth around the limit. `constant_time_compare` wipes by hand instead: it has no such call to go first. If it runs out of depth just there, its copies aren't wiped, which seemed better than ending the program.

Checked by looking: a program hashed a password at run time and then wrote out 512 KiB of its own heap around a new allocation. With the wipes, only the strings the program itself had made were in it; with the wipes taken out, so were the key's words (bcrypt) and its bytes (PBKDF2, `Subtle`). (After running out of depth inside, nothing was left either, but nor was it without the wipes: that shows only that the program goes on.)

Not wiped: the caller's own strings and arrays, registers and stack, OpenSSL's insides, and the array of a password between two calls if depth runs out exactly there.

## Subtle

The loop ors together the xor of each pair of bytes and looks at the sum once, after the loop. Strings are copied to arrays first: `byte_at` for both took 81 ns for 64 bytes, copying, comparing and wiping 25.

The compiler could in principle turn "or it all, then compare with 0" into a loop that stops early. LLVM has no such step, but nothing forbids it, so the sum goes through an `Atomic` and comes back by `swap`, which LLVM doesn't look through. (`Atomic#get` isn't enough: it was optimized away.)

What a release build for arm64 has (`otool -tv`, 2026-12-27):

- compare the sizes, and leave if they differ
- 64 bytes at a time: `ldp`, `eor.16b`, `orr.16b`, with `subs` and `b.ne` on the count; then 8 at a time (`eor.8b`, `orr.8b`); then single bytes (`ldrb`, `eor`, `orr`)
- fold the vector to a byte (`orr` with shifts), `str`, `swpal`, `cmp`, `cset`

Every branch is on a size or a count; none is on contents, and no address depends on them. `constant_time_byte_eq` is `eor`, `sub`, `lsr`.

Timed as well, the same array with its contents changed, best of 60 (ns):

| Bytes | equal | first differs | last differs | all differ |
| --- | --- | --- | --- | --- |
| 16 | 1.17 | 1.17 | 1.17 | 1.17 |
| 64 | 1.40 | 1.40 | 1.40 | 1.40 |
| 100 | 3.49 | 3.44 | 3.45 | 3.45 |
| 4096 | 45.4 | 45.2 | 45.0 | 44.9 |

What the *caller* does with the answer is a branch, of course. The code for x86-64 and WebAssembly wasn't looked at (a WebAssembly engine compiles it once more, and promises nothing).

## PBKDF2

Every number is checked as an `Int64` before it's made an `Int32` for C: 2^32 + 1 iterations would arrive as 1. The size of an empty array is given as 0 with a pointer to one byte of memory, so that no null pointer needs a meaning. (A size of -1 would make OpenSSL look for a zero byte; sizes can't be negative.)

`ERR_set_mark` before the call and `ERR_pop_to_mark` after it, whatever came of it, take off the thread's error queue what the call put there, and leave what was there. `ERR_clear_error` would also have thrown away somebody else's error, still unread. A test leaves one there. The failing path was tried with an `OPENSSL_CONF` that allows only FIPS digests, with no FIPS provider there: `PBKDF2: OpenSSL couldn't make the key`.

## Compared with others

- Hashes Apache's `htpasswd` made for 730 random passwords (0 to 72 bytes, with accents, Hebrew, Chinese and emoji, 10 of each size): all verify here, and none with a character more. 25 are in `test/htpasswd_test.rn`.
- 300 hashes made here, checked by `htpasswd -v`: all accepted.
- PBKDF2 against the RFCs' vectors and Python's `hashlib`.

## Times

Release build, Apple M5, two other builds going on beside it; the best of 8 runs, at two moments (the processor's clock varied: PBKDF2 is the same code each time).

| | Before | Now |
| --- | --- | --- |
| bcrypt, cost 10 | 40 ms | 38.4 to 40.4 ms |
| bcrypt, cost 11 | | 76.7 to 80.8 ms |
| PBKDF2, SHA-256, 100,000 rounds | 7.2 ms | 6.9 to 7.3 ms |
| compare strings, 64 bytes | 216 ns | 23 to 28 ns |
| compare arrays, 64 bytes | | 1.4 ns |

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
