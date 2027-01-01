# How it's put together

| file | what |
| --- | --- |
| `uri.rn` | the struct, its parts, `to_s`, `==`, JSON |
| `parser.rn` | `parse` and its errors |
| `host.rn` | what a host may be; reading and writing brackets |
| `writing.rn` | which bytes a path, query and fragment keep |
| `resolve.rn` | dot segments, `normalize`, `resolve`, `relativize` |
| `encoding.rn` | percent-encoding, and the loops over bytes |
| `params.rn` | `Params`, `Builder`, `get`, `int` |
| `punycode.rn` | Punycode and `to_ascii` |

## Reading

`parse` works from the outside in. It looks once at every byte for a control character or a backslash, then finds the scheme's `:`, the first `#`, the first `?` before it, the authority's end and its last `@`. Those are offsets; the parts are cut out at the end, and the struct is built once, since it's large and copying it costs as much as cutting a part out.

A host is looked at after decoding, not before: `%2F` in a host is as bad as `/`. Refused is what WHATWG forbids in a domain, and any character that Unicode's NFKC normalization turns into one of those, since a program that looks the name up may apply it (CVE-2019-9636).

An error names a byte position, and quotes a host or port up to 60 characters. It doesn't quote what may be a password: in `http://user:pw/x@h` the text after `:` reads as a port, so that message says only where.

## Writing

`to_s` must give text that reads back as the same parts, whatever a program put in them. Each part has its own set of bytes it keeps; the rest is percent-encoded. Three shapes need more: a path `//x` without a host gets `/.` in front, a relative path whose first segment has a `:` gets `./`, and a relative path after an authority gets `/`. Properties in `test/uri_test.rn` check it with random parts.

A `%` in a path, query or fragment stays, as those are kept as written. In a host, user or password it's encoded, as those are kept decoded.

## Hosts and brackets

`new` is made from the fields and can't be changed, so an IPv6 address given without brackets is stored as given, and `host` adds them when it's read. `==`, `hash`, `inspect` and `to_s` all go by the bracketed form.

## Dot segments

One pass from the end of the path. Going that way, the count of `..` seen but not used up yet says whether a segment stays, so nothing is ever taken back. What stays is moved to the end of the same bytes.

A `..` with nothing before it goes, in a relative path too, which is what the RFC's steps give. A test runs those steps as they're written and compares.

`remove_dot_segments` returns a path on its own, which a program may put in a `Location`, so it also makes sure the path doesn't read as a host: `//x` comes out as `/.//x`, and so do the spellings browsers take for that (a backslash, a tab between the slashes). `resolve` and `normalize` keep the plain path, as it may follow a host; `to_s` guards it when it doesn't.

## `relativize`

It makes the short reference, resolves it, and compares: if that isn't the URI asked for, the whole URI is the answer. So the rule in `PART.md` holds whatever the paths are, and the code for the short form needn't know every odd case.

## `Params`

One `Hash` from a name to its values. The hash keeps names in order, and its key is the process's own, so names can't be picked to collide. A name always has at least one value; `set_all!` with none removes it.

`parse` counts the fields before it keeps any. A query with no more bytes than the limit can't have too many, so it isn't counted.

`get` goes over the query without building anything, and compares names after decoding them only when they're long enough to match. It skips to a `?` only in text that starts as a URL does (`/`, `?`, a scheme and `://`): in anything else a `?` is part of a value, and skipping to it would read another value than `parse` does. A URL without a `?` has no parameters.

## Speed

- The questions about bytes are `case`s over ranges, which compile without a branch.
- A check over a whole part looks at every byte and never stops early: the compiler turns that into vector code. Only when something needs encoding is the slow loop used.
- The compiler doesn't inline a function into another file of its drop, so each question sits beside the loop that asks it.

Two figures stay above their targets (`bench/`): `to_s`, where each of up to seven parts is checked and appended on its own and the text grows a few times on the way, and `Params.parse`, where each new name is looked up twice (the hash has no call that finds or inserts) and gets an array of its own.

## Where `PART.md` was open

- `1a:b` isn't a scheme, so it's a path, printed `./1a:b`.
- A scheme set by a program that isn't one is percent-encoded; an empty one prints nothing.
- A user or port without a host makes an authority: `s://u@:5`, which reads back with the host `""`. `resolve` goes by that too: such a reference keeps its own user and port. `opaque?` asks only about the host. A password without a user isn't written.
- `[fe80::1%en0]` is taken as well as `[fe80::1%25en0]`. A `%25` is always the encoded percent sign, so `[fe80::1%25]` is refused, not read as a zone `25`.
- `relativize` takes hosts that differ in ASCII case for the same; what comes back from `resolve` then has the base's spelling. A zone's case counts.
- U+007F at the end of a URL is refused rather than dropped, as the given tests have it.
- `request_target` also encodes what isn't ASCII; `to_s` leaves it in the path, query and fragment.
- `decode`'s block says which characters stay encoded, `encode`'s which stay as they are.
- `space_to_plus` and `plus_to_space` go before the block of `encode` and `decode`: it isn't asked about those spaces and pluses.
- `parse` puts the host in lowercase if the scheme is `http`, `https`, `ws`, `wss` or `ftp`, after decoding it. `resolve` does so for a reference without a scheme. Other schemes' hosts wait for `normalize`: they may be something other than a name to look up.
- A zone's case is kept by `parse` and `normalize`, and may hold unreserved characters only.
- `normalize` leaves an opaque URI's path as it is.
- `query_params=` with no parameters sets the query to `""`.
- `parse` keeps `a=&a=1` as two values; only `add!` replaces an empty one.
- `==` of `Params` ignores the order of names, not of values.
- `to_ascii` applies `MAX_SIZE` to the whole host, and doesn't check DNS's own limits on length.
- `inspect` shows the password, as a derived one would.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
