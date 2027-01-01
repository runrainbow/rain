# Design

    client.rn   the drop, its constants and `ClientError`
    client.rn        `Client`: one request from start to end; connecting
    url.rn           reading a URL; checking a host
    request.rn       checking a request and writing it
    inbound.rn       bytes from a connection: lines, counted bytes, bodies
    response.rn      heads, how a body ends, chunks
    text.rn          kinds of characters; quoting a server's text

## One request

`exec!` checks everything it was given before it touches the network, and
sets one deadline. It takes the kept connection out of the client, so
whatever goes wrong, a connection is only there again when `attempt!` puts
it back, at its end. `Inbound` holds the connection while the answer is
read; `Heading` is the head; `Ending` says how the body ends, decided in one
place from the method, the status and the headers.

## What a server says

A response is refused wherever two programs could read it differently: that
difference is what smuggling is made of. So a line ends in CR LF and has no
other control character but tab, a header is a token and then a colon,
`content-length` is plain digits, `transfer-encoding` is `chunked` alone,
and both together are an error. RFC 9112 would let a client read a folded
line as one, end a line at a lone LF, and prefer the transfer-encoding;
PART.md asks for the strict reading of the first and last, and the lone LF
goes with them.

The same `content-length` twice is accepted, as the RFC allows. A chunked
HTTP/1.0 response is read, but its connection isn't kept.

Everything has a limit: a head 64 KiB, 32 informational responses, a line
before a chunk 4 KiB, all chunk extensions and zeros before chunk sizes 64 KiB
or as much as the body,
100 trailer fields in 64 KiB. Trailer fields must look like headers, and are
dropped: a program that checks headers mustn't find them there. A quoted
piece of a server's text is at most 100 characters and has no character
that could steer a terminal or hide text.

Header names and words such as `chunked` and `close` are compared by ASCII
case only. `downcase` follows Unicode, where a Kelvin sign is a `k`, so this
client would have read `chunKed` as something other programs don't.

## What a message shows

A message ends up in a log, so it leaves out what may be secret:

- a header's value, whoever sent it: the header is named, and a line or name
  that isn't one is quoted only up to where it stops being a token;
- a URL's user part and all from its first `?` or `#`, also in a request's
  target, in a host, and in the first line of a server that isn't HTTP (it
  may say what it was sent). When the user part may not end where it should
  (an `@` or a `%40` further on, a port that can't be one), all after the
  scheme goes.

A `content-length`, `transfer-encoding`, status or chunk size that's refused
is still quoted. A path is quoted too: a secret in one is shown.

## Memory

A server's word about a length only decides when to stop. The pieces read
are kept as they came and put together once, so memory follows what has
come; when half of a body of a known length is here, the array for all of
it is made, at most twice what was sent. A body is in the `Response` as
bytes and as text, so 8 MB of it takes 16 MB, and a third such array while
one is made from another.

## Time

Every read gets the same deadline, and looks at the clock first: a read
that finds bytes waiting doesn't, so a server that keeps sending would never
meet it. Looking up a name, connecting and TLS take no deadline in Rain; they
run in a fiber of a scope that has the time that's left.

A `timeout` that's over from the start, a negative one too, is a
`TimeoutError` before anything is sent. Sums with a caller's `Duration`
saturate, and what's left is only computed once the deadline is known to be
ahead, so no `Duration` overflows.

## A kept connection

Before it's used again the socket is asked whether anything happened to it.
If it ended, nothing has been sent yet, so any request goes on a new
connection. If bytes are waiting, no request asked for them, and they'd be
taken for the next answer: it's closed. Over TLS the socket can hold a new
session ticket, so there a read that may not wait is tried instead. A
connection on which bytes were left behind an answer isn't kept at all, nor
is one after CONNECT or 101.

A server may still close just as the request is on its way. The client can't
tell whether it was carried out, so only methods that do the same twice as
once (GET, HEAD, PUT, DELETE, OPTIONS, TRACE) are sent again, once, on a new
connection, and only when not one byte of an answer came. POST, PATCH and
unknown methods are an error: sending a payment twice is worse than telling
the caller. A first connection's failure is never retried.

## Whom it talks to

URLs are read strictly, for the same reason as responses: a check elsewhere
and this client must agree on the host. A backslash, a control character or
a space anywhere, a host with a `%`, or brackets around anything but an IPv6
address are errors. The host is what follows the last `@`.

`deny_private` looks the name up itself, refuses if any address isn't public
(one private address among public ones is enough), and connects to one of
the addresses it checked. A second lookup could answer differently (DNS
rebinding), so there is none. How the address is written doesn't matter,
since the check is on what the system made of it: `0x7f.1` is 127.0.0.1, and
macOS reads `0177.0.0.1` as 177.0.0.1. The name still goes into the `host`
header and the TLS check.

## Choices the brief left open

- TLS over a Unix socket, and `deny_private` with one, are errors.
- A Unix socket's `host` header is `localhost`; an IPv6 zone isn't sent.
- `transfer-encoding` in a request is refused, and a `content-length` must
  be the body's own.
- A CONNECT target is a host and a port; TRACE takes no body.
- When writing a body fails, an answer that's already here is still read: a
  server may refuse a large upload early.
- `http://a.example:/` has the scheme's port, as RFC 3986 has it.
- `Http::Params` in API.txt isn't here: PART.md doesn't list it, and it
  belongs to the server's side.

## Tests

All in `test/`, through the public API only, so each file can also run as a
program of its own. `rain test` runs the unit, property, fuzz and
hostile-server tests. `test/given.sh` runs the given programs with this
client in place of the standard one, `test/fixtures/make_certs.sh` makes the
certificates again, and `bench/run.sh` runs the benchmark.

`test/fuzz_test.rn` has a server on a Unix socket that writes a response's
bytes whole, in two pieces and one at a time. The client must make the same
of each, and the answer to its next request must be the next connection's.
Between two pieces the server sleeps for a nanosecond, which lets the client
read the first (`sleep(0.seconds)` doesn't). That it does was checked by
making the reader forget, on purpose, a CR at the end of a piece: both fuzz
tests then fail, in dev and in release builds.

What these tests can't see from outside:

- The `host` header without a port, for port 80 over HTTP and 443 over TLS:
  a server on those ports would be needed. (`host_field` in request.rn.)
- That an IPv6 zone is left out of the `host` header: it needs an address
  with a zone, which differs between machines.
- In the fuzz tests, whether a connection would have been kept: the server
  closes each one, since an answer may only end there. Fixed cases in
  `test/connection_test.rn` see it, by the number of the connection.
- What's asked for with a URL whose host isn't this machine. The tests use
  the same URLs with this machine's address in the host's place.
- DNS rebinding: it needs a name whose address changes.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
