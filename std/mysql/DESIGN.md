# Design

A MySQL client in Rain, for MySQL 5.7 and later. The server is treated as someone else's program: nothing it says is believed before it's checked.

## The files

| File | What it does |
| --- | --- |
| `mysql.rn` | `connect`: checks the options, and puts all of connecting under one time limit |
| `options.rn` | `Options`, `SslMode`, reading and writing URLs |
| `errors.rn` | `MysqlError`; making server text safe to print; reading the server's error message |
| `bytes.rn` | Numbers and runs of bytes; `Scan`, a walk through one message |
| `wire.rn` | `Wire`: frames, sequence numbers, sizes, the socket or TLS |
| `trust.rn` | TLS settings |
| `login.rn` | From the greeting to the server's OK |
| `columns.rn` | `Column`, and what reading its values takes |
| `text_form.rn` | A binary value as the text the server would write |
| `rows.rn` | `Row`, and the batches rows come in |
| `connection.rn` | `Connection`, `Statement`, `Result` |

## Reading

`Wire` keeps bytes where the socket's read put them. A message is a range in that array, so most messages cost neither a copy nor a system call. Only a message larger than one read (64 KiB) is put together elsewhere: its first frame in blocks of 1 MiB, then the whole. Memory for the whole is set aside once the first frame has come, so a header that claims 16 MiB costs nothing by itself. A message of 15 MB takes about 33 MB while it's put together.

Until the login is done a message may have 16 KiB at most, whatever `max_packet` says; a larger one is a `TooLarge` error as soon as its header has come. A login has only names, a nonce, a key and errors of a few hundred bytes, and 16 KiB is the size the server's own buffer has by default (`net_buffer_length`).

`Scan` walks one message. A length that goes past the end makes it fail for good, and everything read from then on is zero or empty, so a parser reads all its fields and looks at `failed` once.

Rows are handed out from a batch: all whole rows that came in one read, with a table of where each cell starts and how long it is. Each row is checked to its last byte when the batch is made, and it must use its message up exactly. A `Row` is a share of the batch and a position, so it needs no memory of its own, and a value is only read out when it's asked for. The cost is that one kept row keeps its batch, about 64 KiB.

## One reading for both kinds of result

A text query sends text; a prepared statement sends binary numbers and dates. `Row#string` makes the server's text from the binary form, down to when a DOUBLE gets an exponent. Where the text has fewer digits than the binary value (FLOAT, or a DOUBLE with fixed decimals), the number is read back from the text, so `float64` is the same either way too. The live tests compare every type and 100,000 floats.

Text is checked: a value whose bytes aren't UTF-8 is an error for `string`, not a string with replaced characters.

## The collation

The login asks for the collation the server itself has for `utf8mb4` by default, so text compares as its documentation says: `utf8mb4_0900_ai_ci` (255) when the version is 8 or more, `utf8mb4_general_ci` (45) for older ones, for a version that names MariaDB, and for one that can't be read. MariaDB 11.5 and later have `utf8mb4_uca1400_ai_ci` by default, and get `utf8mb4_general_ci` too: `set collation_connection` changes it.

## Sending

A message's size is worked out before anything is written, so the frames can be opened with the right sizes and a value over `max_packet` is refused with nothing sent. Large values go out in pieces of 256 KiB and are never held a second time. A payload that ends exactly at a frame's limit gets the empty frame that ends it; without it the next command would be read as more of this one.

Closing a prepared statement has no answer, so it's sent along with the next command. That makes `query!` with parameters two round trips, not three.

## Errors and the connection

- The server's own errors, `Usage`, `Value` and a `TooLarge` before sending leave the connection as it was.
- A timeout, a cancelled fiber, a broken socket, or bytes that make no sense close it at once, because nobody knows any more where the two sides are. `Wire#fail!` does both, so no path can forget.
- Before each command nothing unread may be left over; if there is, someone sent what wasn't asked for.
- When the server hangs up it often says why in a message nobody asked for. That text goes in the error; the connection is over all the same.

## Security

1. **TLS or nothing.** Over TCP the default is `VerifyIdentity`. `Required` and up fail when the server doesn't offer TLS, before anything is sent. Bytes that come with the greeting end the connection, so nothing read in the clear can be taken for something that came by TLS. `Preferred` and `Required` don't check the certificate, and `Preferred` goes on without TLS, as MySQL's own modes of those names do: neither stops someone in between.
2. **Certificates.** `ssl_ca` is trusted alone: std's client context also trusts the system's authorities, and with `VerifyCa`, which doesn't look at the name, any certificate one of those signed would do, so `Tls::Context#clear_ca_certificates!` comes before `ca_certificates!`. Only the subject alternative names count, not the common name: `alternative_names_only!`. The driver calls no C itself, so a program that uses it needs no `ffi`.
3. **Files.** The capability to send local files isn't offered, and a request for one ends the connection.
4. **Passwords.** Three login methods are answered; any other name is an error. The password itself is only sent over TLS, or on a Unix socket for `caching_sha2_password`. What's sent otherwise is a proof made with the server's nonce, or the password sealed by RSA. A proof can still be tried against guesses by whoever sees it, which is why a connection without TLS has to be asked for. The method can change once.
5. **RSA.** Only with a key file, or with `get_server_public_key`. That holds on a Unix socket too for `sha256_password`, whose server wants the password sealed there. A key that comes unasked isn't used. A key taken from the server without TLS can be anyone's; the option's comment says so.
6. **A second factor** isn't supported, but the driver claims the capability: the server then says that it wants another method, and that's an `Auth` error with the method's name. Without the claim the server says the password is wrong, which it isn't. Nothing is sent in answer.
7. **What's shown.** Server text loses control and invisible characters and is cut, before the rest of it is made into text. During the login the password is taken out of it first, from the whole message, since half a password at a cut wouldn't be found. Buffers that held the password are overwritten, as far as Rain allows: strings in `Options` aren't.

A server can still send rows, or results of a procedure, without end. Each read has its time limit but the whole doesn't; a scope with a timeout around the call is what stops that.

## Not there

A pool, compression, several statements in one query, cursors, sending local files, a second factor, and old servers without login plugins (before 5.7).

## Tests

- `rain test`: options, the login, the protocol and the fuzz test, against a fake server in `std/mysql/test/fake.rn` that follows a script and keeps what it's sent.
- `python3 std/mysql/test/live.py`: all of those, and the live tests, on a MySQL server it starts and stops.
- `FUZZ_SESSIONS=40000 FUZZ_SEED=7 rain test mysql/test/fuzz_test.rn` in `std/`: more damage, from another start.
- `tests/fixtures/mysql/` holds certificates and keys made for these tests only.

## Speed

`python3 bench/mysql/run.py`, on an Apple silicon Mac (2026-12-26). Each run gives the median of 5; these are the lowest and highest of three runs:

| task | this driver | MySQL's C client | target |
| --- | --- | --- | --- |
| connect | 0.014 s | 0.013 to 0.014 s | 0.014 s |
| ping | 0.248 to 0.252 s | 0.231 to 0.232 s | 0.246 s |
| point | 0.336 to 0.355 s | 0.335 to 0.349 s | 0.375 s |
| text | 0.335 to 0.336 s | 0.357 to 0.365 s | 0.40 s |
| binary | 0.372 to 0.373 s | 0.257 to 0.259 s | 0.40 s |
| insert | 0.356 to 0.371 s | 0.346 to 0.389 s | 0.368 s |
| blob | 0.776 to 0.806 s, 279 MB | 0.586 to 0.604 s, 133 MB | 0.80 s, 300 MB |

`ping`, `insert` and `blob` are close enough to their targets that a run can land on either side; `ping` was 1 to 2% over in all three.

What made the difference: rows from a batch, a date written into bytes instead of joined strings, each batch holding the numbers it needs to read its values (a `Shared` costs a lock on each look), and few large arrays instead of one that grows. About 0.1 s and half the memory of `blob` is the benchmark's own `blob.clone`.
