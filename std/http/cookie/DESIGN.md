# How it's put together

| file | what's in it |
| --- | --- |
| `cookie.rn` | the entry |
| `cookie.rn` | `CookieError`, `Cookie`, `Cookie::SameSite` |
| `cookies.rn` | `Cookies` |
| `http_date.rn` | `format_time`, `parse_time` |
| `details.rn` | a cookie's attributes together: reading, writing, the prefixes' rules |
| `grammar.rn` | finding a header's parts, and what each may hold |
| `attribute.rn` | the attributes' names |
| `instant.rn` | a `Time`, kept small |

## One way in

A `Cookie` can only hold what a header can carry, so writing one checks
nothing. `private new` leaves `create`, the two parsers and the setters as
ways in, and all of them use the same rules in `grammar.rn` (`name_in?`,
`value_in?`, `path_in?`, `domain_in?`, `extension?`). Setters work on a copy of
the details and put it back only once the prefix's rule holds (`put!`), so an
error leaves the cookie as it was without anything to undo.

## Look first, copy once

A rule takes a text and a `Span` of it: two numbers. The parsers find a part's
spans, trim and unquote them by moving the numbers, check them where they
stand, and copy the name and value out only when both are good. `Parts` looks
for `;` and the first `=` in one pass. Searching for the `=` on its own would go past
the `;`, and a header of `a;a;a;...` would then take quadratic time.

Names of attributes and prefixes are compared with ASCII's cases only, and
only spaces and tabs are trimmed. `String#strip` and `String#downcase` know
Unicode, which is what makes `U+2000 __Host-id` or a Kelvin sign in a domain
into something else; `downcase` is used only on a domain already known to be
ASCII.

## What is where in memory

A request's cookies have a name, a value and nothing else, and are moved
several times on their way into `Cookies`. With every attribute inline a cookie
was 272 bytes, and about half the time went on moving and dropping it. So:

- The attributes are in `Details`, behind a `Box`, nil until there's one. A
  request's cookie is a third of the size, and `create` pays one allocation.
  This is why `path`, `domain`, `extension`, `max_age`, `expires`,
  `samesite` and `http_only` are methods returning copies, not `getter`s
  lending a field. Callers write the same thing.
- A `Time` owns its location's name and zones: 88 bytes and three buffers.
  `Instant` keeps the two numbers and makes the `Time` again when asked, for
  UTC; a time in another location is kept whole, in a box.
- A header's cookies share one reading of the clock.

`Cookies` is a `Hash` from name to cookie and nothing more. The hash keeps
order, replaces in place, deletes without moving the rest, and is keyed at
random, so chosen names can't be made to collide. A list with an index beside
it would save copying each name, and need its own care when a cookie is
deleted.

`grammar.rn` holds all that runs per byte, in one file, because the compiler
puts a function into its callers only within a file of the same drop.
Splitting it made the parsers clearly slower.

`Cookie.create` checks through one method that returns a message, not a row
of early returns, since each `return CookieError.new(...)` adds a place for
its result that every call clears.

## Dates

`format_time` writes over the bytes of a sample line, since everything in the
form has a fixed place. The date comes from a count of days by a published
method (named in the code). `parse_time` reads from left to right with a small
reader; the comma after the weekday, the dash after the day and the length of
the weekday decide which form it is. `Time` does the calendar (`days_in_month`,
`absolute_days`). A zone can push a date out of the years 1 to 9999; that's nil
too.

## Choices the brief left open

- **An extension that names an attribute with a field** (`Domain=x`, `Secure`,
  `path`) is `Invalid cookie extension`. `PART.md`'s rule alone would allow it,
  and `create("__Host-id", "1", extension: "Domain=example.com")` would then
  write a `__Host-` cookie with a domain. The parser never made such a one. To
  undo it: the last line of `extension?`.
- **A value with a space at an end** is written in double quotes by
  `to_set_cookie_header` (not by `to_cookie_header`). `PART.md` says
  `name=value`, and also that quotes keep the spaces inside, and
  `fuzz_excerpt.rn` asserts that a line that was read and written reads back the
  same. For `a=" "` these can't all hold; the fuzzer finds it at once. Quoted, the
  value also comes back from a browser unchanged.
- **Prefixed cookies in a request** (`__Host-id=1` in a `cookie` header) are
  given what the prefix asks for (secure, path `/`), as `create` does. Otherwise
  such a cookie would break its own rule, and no setter could mend it.
- **`__Host-` without a path** in a `set-cookie` line gets `/`, as the comment in
  `cookie_security_test.rn` says.
- **Domains**: labels of 1 to 63 letters, digits and inner hyphens, 253 in all.
  A dot at the end is refused (RFC 952). A name whose last label is a number
  must be an IPv4 address, without zeros in front.
- **Paths** needn't start with `/`, as `PART.md` has it, though browsers ignore
  those that don't.
- **`SameSite=None` without `Secure`** is kept as it's given. Browsers refuse it.
- **Zones**: RFC 850's form and its four-digit variant take `GMT`, `UTC`, `UT`
  and `Z` only. `PART.md`'s sentence could be read as allowing the American names
  there, but the test has `PST` as nil. Without a zone they are nil.
- **`Sun Nov 6 08:49:37 1994`**, one space before a one-digit day, is read as
  `asctime`'s too.
- **`format_time` outside the years 1 to 9999** gives the nearest time the form
  can hold, since it has no way to fail and mustn't write a date others can't
  read.
- **`create`'s `max_age`** may be over 400 days, as `PART.md` limits only what is
  read. A fraction of a second is cut off when written.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
