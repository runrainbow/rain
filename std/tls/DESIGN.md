# TLS contexts and sockets: how it's put together, and why

`Context` holds settings, `Socket` is one connection. OpenSSL does the
protocol and the cryptography; this drop decides what it's allowed to do,
waits for it in Rain's way, and turns every doubtful answer into an error.

| File | What's in it |
|---|---|
| `tls.rn`, `rsa.rn` | given: certificate names, RSA |
| `lib.rn` | OpenSSL's functions (given, extended) |
| `error.rn` | `TlsError`, and reading OpenSSL's error queue |
| `names.rn` | what counts as a host name or an address |
| `context.rn` | `Context`: the public side |
| `settings.rn` | the `SSL_CTX` behind it; reading PEM |
| `client_hello.rn` | the client's first message, read for its name |
| `engine.rn` | one `SSL`: every call that can wait or fail |
| `socket.rn` | `Socket`: handshake, reading, writing, closing |

## The context

A `Context` is a handle to a `Shared(Settings)`, so contexts can be shared
by threads and changed while connections are made. OpenSSL's rule is that an
`SSL_CTX` isn't changed while another thread reads it, and a handshake
reads some of it long after `SSL_new`. Three answers to that:

- **Changes and `SSL_new` run under the `Shared`'s borrow**, never during a
  wait. `SSL_new` copies most settings.
- **What a handshake reads late is pinned to the connection.** The store of
  trusted certificates is set on each `SSL`, so `clear_ca_certificates!`
  can't free it under a running handshake.
- **ALPN lists live as long as the context**, and the server's callback is
  installed when the context is made. Setting protocols over and over on one
  context keeps every list (a few bytes each) until the context goes.

`test/threads_test.rn` runs 400 connections on all threads while one more
thread changes everything; it passes under the address sanitizer.

A certificate and its key are given to OpenSSL together, once both are
here and belong together, so a failed load changes nothing. That also means
a context can't go over to another key: make a new context for it (the
error says `key values mismatch`).

### What is refused

- **Older than TLS 1.2.**
- **RSA key exchange** in TLS 1.2 (`DEFAULT:!kRSA`): no forward secrecy,
  and the home of Bleichenbacher's attack (RFC 9325 §4.1).
- **Weak keys and signatures**: security level at least 2 (RSA from 2,048
  bits, no SHA-1). It's OpenSSL's own default from 3.2, and 3.0's is 1. A
  system that sets a higher one keeps it.
- **Renegotiation, compression, compressed certificates** (small messages
  that unpack into big ones).
- **Chain building.** What's sent is what's in the file. Else trusting a
  certificate for one thing would send it for another.
- **A certificate file with a broken block**, even after good ones.
  OpenSSL's reader passes over a block whose first line is damaged, so the
  `BEGIN` and `END` lines are counted too.
- **Encrypted keys**, without asking on the terminal.

Private keys are read through OpenSSL's memory that wipes itself, and the
Rain copy of the text is wiped on every way out. A caller's own `String` is
the caller's.

## Names

`PeerName.parse` takes a DNS name or an address, and nothing else. OpenSSL
reads an empty name as "don't check" and other odd ones in ways of its own,
so they never get there. Numbers that some resolvers take for addresses
(`1.2.3`, `0x7f.1`) are refused. A name is checked against the alternative
names only, never the common name, with `*` only for one whole label; an
address only against addresses.

After the handshake the client asks again: was there a certificate, did it
pass, is it for this name? OpenSSL has already failed the handshake
otherwise. But "no error" is what a forgotten setting looks like too, so
trust takes a yes.

## The name first

Today's bug is that OpenSSL doesn't call the certificate callback on a
resumed handshake, so a returning browser ended up on the wrong context.
Here the name is known before OpenSSL starts: `ClientHello` reads the first
message, the proc picks a context, and then the `SSL` is made and given the
bytes from memory before it goes over to the socket. Picking is the same for
new and returning clients, and the proc runs as ordinary Rain code that may
wait.

Two readers of one message is a risk: they must not disagree. So:

- The reader here is stricter than OpenSSL. Two names, two extensions,
  lengths that don't add up, empty records, anything after the message: a
  "decode error" alert, and OpenSSL never sees it.
- After the handshake the name OpenSSL saw must be the one the context was
  picked for. That also covers a client that is told to start over
  (HelloRetryRequest) and then asks for another name.
- What isn't TLS goes to OpenSSL for the sake of its messages
  (`http request`), and could never end as a connection.
- Memory is limited: 64 KiB of message, 128 KiB with its headers.

The connection is made from the context that **listens**, and takes over
the picked one's certificate, key, client checking and trusted
certificates. Protocols (ALPN) are the listening one's; the newer of the
two `min_version`s counts. OpenSSL keeps an RSA and an EC certificate side
by side, so the listening one's are cleared first: before that, a client
that likes RSA got the wrong site's certificate from a picked EC context
(there's a test). `SSL_certs_clear` does it. It has been in the public
header since 1.0.2 but has no manual page. A picked context without a
certificate is an error, not the listening one's certificate.

## Sessions

- Tickets only; nothing is kept in the server. They're encrypted with keys
  OpenSSL makes for each context, that live as long as it does. A server
  that runs for months should make a new context now and then, for forward
  secrecy of resumed TLS 1.2 sessions.
- A ticket is tied (session id context) to SHA-256 of the picked context's
  number and the name asked for. Under another name, or once the name has
  another context, it's no use and the handshake is a full one. The number is
  a counter: an address could be a later context's.
- **A server that checks clients gives out no tickets and takes none.** A
  ticket stands for a check done then, under what was trusted then
  (CVE-2025-68121 was about that). If a session came back all the same, the
  handshake is refused.
- Early data (0-RTT) is off, OpenSSL's default: it can be replayed.
- The client doesn't resume.

## Waiting

`Engine` never waits: a call comes back with a `Step`, and `Socket` parks
the fiber with `Net.wait_for`. OpenSSL's error queue belongs to the thread,
and other fibers run on it during a wait, so every call clears the queue
before and empties it after.

`SSL_MODE_AUTO_RETRY` is off. With it a read stays inside OpenSSL for as
long as records without data keep coming. Measured with 200,000 to 800,000
key updates and a deadline of 50 ms: 50 ms with it off, 92 to 411 ms with it
on. A big write looks at the clock every 256 KiB.

**Reading** asks OpenSSL first how much there is, so the array is as big
as what's returned. `read!` keeps back the start of a character (3 bytes at
most). The connection ending without a close message is an error of its
own, and so is a reset.

**Writing**: after a write that's given up, OpenSSL would send the *old*
bytes with the next call. So nothing is written after it, the close message
included.

**Closing** sends the close message if it can go at once, then reads once
without waiting: a connection closed with unread bytes is reset, and the
reset can overtake what was just sent. A client that only writes has the
server's tickets unread. Without that read about one run in three of its
test lost the data.

## Speed

The author's own benchmark (`bench/std/secrets.rn` has tasks like it), both
ends on one thread of an Apple M-series Mac that others were using too:

| | target | measured |
|---|---|---|
| full handshake, both sides | 0.62 ms | 0.42 to 0.45 ms |
| 64 KiB writes | 2 GB/s | 2.02 to 2.08 GB/s when quiet, less under load |
| 100 bytes there and back | 18 us | 14.2 to 17.3 us |

Most of the time of a big transfer is in the system calls (one write and
two reads a record) and AES. Reading ahead would save a call a record.
OpenSSL's manual advises against it with `AUTO_RETRY` off: a whole record
could sit in OpenSSL's buffer while the fiber waits for the socket.

A program of the author's that makes and breaks connections in every way:
2,000 rounds of three stayed at 8.1 MB, and macOS's `leaks` found none.

## Second lines

Some checks can be taken out without a test failing, because OpenSSL 3.5
does the same by itself: the security level, the oldest version, the
certificate's purpose, no chain building, the deadline after each record,
and no close message with half a record waiting. They're here because its
defaults differ between versions and systems, or aren't promised.

---

`BRIEF5.md`, `PART.md`, `API.txt` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared5` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
