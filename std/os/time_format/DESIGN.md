# Design

| File | Holds |
| --- | --- |
| `time_format.rn` | The ten public functions |
| `calendar.rn` | Days to dates and back, ISO weeks, `Moment` |
| `directive.rn` | Which `%` sequences are directives, and the shorthands |
| `writer.rn` | `Writer`: the text being made |
| `reader.rn` | `Reader`: where reading has got to |
| `found.rn` | `Found`: what a text said, and whether that makes a time |
| `parser.rn` | Reading with a pattern |
| `standards.rn` | Reading RFC 3339, ISO 8601 and RFC 5322 |

## Calendar

A date is a number of days since Monday, 0001-01-01. `YearDay.of` divides
by the lengths of 400, 100, 4 and 1 years in turn, which gives the year, the
place in it and whether it's a leap year at once. The month is guessed as
`index / 32` and is that or the next one, so one look at the table of days
before each month settles it. An ISO week belongs to the year of its Thursday,
and that one fact gives the week's year, its number, and whether a year has
a week 53.

`Moment` is a time taken apart once; everything written comes from it.

## Patterns

Writing and reading walk the pattern themselves, straight through, and share
`Directive.at` for what follows a `%`. A directive without a flag isn't
looked up there: any letter is returned, and one no `case` branch takes is
literal text, `%` first and the rest read as ordinary pattern. `%c`, `%F` and
the like are patterns themselves, run by the same code one level down.

## Reading

`Reader` keeps the first failure and where it was; from then on nothing
matches and it doesn't move. So the readers are a plain list of what comes
next, with one check at the end, and an error costs nothing until there is one.
Every step moves forward or ends, so time is linear. Nested comments are a
counter.

`Found` holds each part as it was read, unchecked. All range checks are in
one place, `Found#time`, and only then is anything built: dates from year,
month and day if a month or day was read, else from the day of the year, else
from the ISO week.

An offset's five forms all have different lengths. One function reads them,
and the strict readers look at how far it moved.

A zone's name is checked for letters (no dots, so no path out of the zone
folder) and looked up after the whole text is read, once, however many `%Z` a
pattern has. Only `parse` and `parse_zoned` can reach that lookup, so the
fixed forms don't pull `fs.read` and `env` into a program that uses them.

## Where the brief was open

- `%L`, `%3N` and `%6N` read a fraction, as `%N` does: `.5` is half a second,
  not 5 ms.
- `%s` counts alone, so a fraction read next to it is dropped.
- `%Y` wins over `%C` and `%y`; a month or day over `%j`, and `%j` over a
  week. `%j` without any year is checked (1 to 366) and then not used.
- `%G %V` without a day is that week's Monday. A day's name gives the day as
  `%u` does.
- `%e %_m %k %l` read two characters at most, a blank included. `%d %m %H %I`
  never write a blank, so one before them is skipped and two digits may still
  follow.
- An hour is on a 12-hour clock if `%I` or `%l` read it, whether or not am or
  pm comes too: 12 is 0 and PM adds 12 to an hour below 12. For `%H` and `%k`
  am or pm is read and not used. When a pattern has both, the last one counts.
- `%z` and its forms take `UTC` in any case, as `%Z` does; `parse_rfc3339`
  doesn't.
- `%^Z` writes what `Time::Location::Zone` says its name is. It reads as `%Z`
  does, and an abbreviation doesn't always name a zone: `CET` reads, `CEST`
  is an error.
- Any ASCII white space in a pattern, `%n` and `%t` match any run of it, or none.
- `%Z` takes the longest run of letters, digits and `/_+-`. RFC 5322's named
  zones are fixed offsets (`-05:00`), whose name isn't kept. The military
  letters aren't names there, only in `parse_rfc2822`.
- The fixed forms must end where the time does. RFC 5322 comments may follow.
- `24:00:00` is taken by all four readers, though RFC 3339 and 5322 stop at
  23: `PART.md` says it once for all reading.
- ISO 8601: capital `T` and `Z` only, a comma or a dot before the fraction,
  `+hh` in both forms, no week or ordinal dates.
- RFC 5322: a zone it doesn't list is an error. The RFC would take it as
  UTC, which gives a wrong time for `CET` without saying so. `J` isn't a
  military zone. `-0000` reads as `+0000`.
- A time has to be in the years 1 to 9999 both in UTC and on its own clock,
  since `Time`'s methods panic outside them. The check in UTC is made only when
  the text gave a year (`%Y %C %y %G %g`) or `%s`. Without one, January 1 of
  year 1 is only a stand-in, and `0:30` has to read in Berlin too. Such a
  time's date means nothing, and turned to UTC it can fall before year 1,
  where the methods that work on days panic. The doc comment of `parse` says
  so.
- `Local` and `localtime` are unknown names for `%Z`: a text that could use
  them would learn which zone the machine is in. `format` still writes `Local`
  for that location, so such a text doesn't read back.
- `to_rfc3339` and `%z` cut an offset's seconds, so for a zone's offset before
  about 1930 the text is up to a minute off. RFC 3339 has no way to write it.
- Messages count characters from 1. They quote at most 100 bytes of the text,
  escaped.

## Speed

- One byte buffer, turned into a `String` once.
- `byte_at_or_nil` for the pattern: `byte_at` isn't inlined, since it holds the
  code for its panic's message, and costs about 2 ns a byte.
- ASCII characters come from a table: `chr` is a call that checks for more.
- `%^Z` is written by a method of its own: inside the big `case` it slowed every
  directive by a tenth.
- Names are lent from their array, not copied into a variable.
- `Found` is filled in place. Returned in a union, it was copied at each level.

---

`BRIEF.md`, `PART.md` and `API.txt` were the task its author got: the rules, the behaviour wanted and the public names. `../shared` held those files of Rain it was allowed to read. None of them is part of the library, and the names of files here were changed when the code moved in.
