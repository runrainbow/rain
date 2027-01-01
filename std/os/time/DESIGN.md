# How it's put together

## A time

`Time` holds seconds, nanoseconds, a location and the location's offset at that moment.

- The seconds are kept as seconds since year 1, as `time_format` makes them (`Time.new(utc, ns, location)`), but with wrapping arithmetic. So what a `Time` can hold is exactly every `Int64` of *Unix* seconds, and `Time.unix` never fails. `from_seconds` counts from year 1 and can name moments before that range; those stop at the first time there is.
- The offset is looked up once, when a time gets its location. Asking for the hour, the day and the year is then arithmetic. A time made with the bare `new` has a stand-in for the offset and looks it up when asked.
- `since` stops at the longest and shortest `Duration`. Comparing goes by seconds and nanoseconds alone.

`TimeWall` is a clock on a wall: a day and a second of it. Its two parts always fit, also where the sum of a Unix time and an offset doesn't fit an `Int64`. All parts and all moving go through it. `TimeDate` turns days into dates and back without loops or tables.

## A location

A location is nil for UTC or a counted reference to one `TimeZoneTable`: name, zones, the file's transitions, and what comes after them. So a UTC time allocates nothing, and a copy of a location counts a reference. Since the table is shared and can't be lent out through `Shared`, `zones`, `transitions` and `name` give copies.

- `TimeZoneFile` reads TZif. Each count is held against the bytes there are before anything is made, so memory is in proportion to the input. At most 256 zones (an index is a byte) with names of at most 64 visible ASCII characters: a small file can't point 256 zones at one long name.
- `TimeRuleReader` reads the rule at a file's end, or in `TZ`.
- `TimeYearlyChanges` answers for any year from the rule in constant time: it works out the changes of the year and its neighbours. Far from 1970 it moves by whole 400-year cycles, after which the calendar repeats to the second.

A rule whose two changes come in one order in some years and in the other in others has no sensible meaning, and counts as malformed. Summer time that never ends (or never begins) becomes a single zone.

After the last transition, that transition's own zone holds until the rule's *next* change. They normally agree; for Nuuk in 2023 and Ojinaga in 2022 they don't, and `zdump` reads them this way too.

## One rule for wall times

`TimeZoneTable.find` walks the stretches of constant offset in which the wall time could fall, from the furthest east a clock can be to the furthest west, and takes the first moment that shows it. If none does, the clock jumped over it, and the offset before that jump is used. Both give "the offset before the change", for summer time and for any other change. A time jumped over by one change and shown after a second one is shown: it does exist.

The walk is bounded by about two days of transitions. A hostile file with a transition every second makes one lookup cost as many steps as it has transitions in those two days, never more than the file's size.

## Beginnings and ends

- Year to day: the first moment the clock reaches the beginning, so a day whose midnight is skipped begins with its first instant. An end is the last nanosecond before the skipped time.
- Hour, minute and second stay on the time's own side of a repeated hour. At the second 1:30 of a November night, the hour begins at the second 1:00.
- Always `beginning <= time <= end`; a test holds this around every transition of 13 zones.

## Choices the brief left open

- `week_date` and `month_week_date` are in UTC unless a location is given (`BEHAVIOUR.md` shows `Z`).
- `DayOfWeek.from_value` takes 1 to 7 and panics with `Invalid day of week: N`.
- `+ 0 months` and `shift` with nothing give the same moment back, also in a repeated hour.
- Years outside 1 to 9999 can come out of `unix` and of arithmetic; only making a time from parts is limited.
- `TZ`: a zone's name first, then a rule. A location from a rule is named `Local`. `/etc/localtime` is the system's setting, and a path in one of the system's zone folders is the zone named by the rest, checked like any name and never read as a rule. Any other path is UTC without a file being read, and so is `TZ=Local`. The macOS folders count on every system.
- Names of zones: at most 128 bytes. Leap seconds in a file are read past and not used. Bytes after the footer are ignored.

## Tests and checks

- `test/`: `wall_test.rn` (wall times, arithmetic, beginnings and ends, weeks), `ends_test.rn` (extreme numbers, names, settings), `zone_file_test.rn` (files and rules, damaged and hostile, and a fuzz test). Wall times are held against trying every second they could be, and dates against counting 800 years day by day.
- `check/`: a program that writes down every stretch and many wall times of every zone. `compare.py PROGRAM` holds them against Python, `compare_zdump.py PROGRAM` against `zdump`, `make_rules.py FOLDER` makes zone files with random rules. `TZDIR` chooses another folder of zones.
- `with_format/`: `run.sh` puts this part and `time_format` in one drop and runs `time_format`'s tests and `printing_test.rn` on it. `time_format.patch` has the two changes `time_format` needs to print the first and last times there are; `run.sh patched` runs with them.
- `bench/`: the brief's table and a few more.

---

`BRIEF6.md`, `PART.md`, `API.txt`, `BEHAVIOUR.md` and `given/` were the task its author got: the rules, the behaviour wanted, the public names and Rain's own tests. `../shared6` held those files of Rain it was allowed to read. None of them is part of the library, and files and private types have other names here than when it was written.
