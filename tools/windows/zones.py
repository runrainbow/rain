#!/usr/bin/env python3
"""Writes `win_zones`, the table of Windows' time zones in runtime/rain_rt.c.

    python3 tools/windows/zones.py windowsZones.xml YEAR [--check]

The XML is common/supplemental/windowsZones.xml of a release of Unicode's
CLDR (https://github.com/unicode-org/cldr; Unicode License v3, see NOTICE):
which IANA names belong to each Windows zone. The abbreviations are those the
system's tz database (public domain) has for the names in YEAR: take the next
one, so that a zone that has just changed its rules gets its new names.
`--check` only says whether the table is up to date.
"""

import datetime as dt
import pathlib
import re
import sys
import xml.etree.ElementTree as xml
import zoneinfo

RUNTIME = pathlib.Path(__file__).resolve().parents[2] / "runtime" / "rain_rt.c"
SUFFIX = " Standard Time"
WIDTH = 88


def abbreviations(name, year):
    """What `name` is called in standard time and in daylight time: the
    smaller and the larger offset of the year, which is how Windows sees it
    (Ireland's own law has it the other way round)."""
    zone = zoneinfo.ZoneInfo(name)
    seen = {}
    for day in range(366):
        at = dt.datetime(year, 1, 1, 12, tzinfo=dt.timezone.utc) + dt.timedelta(days=day)
        local = at.astimezone(zone)
        seen[local.utcoffset()] = local.tzname()
    return seen[min(seen)], seen[max(seen)]


def rows(path, year):
    """Each Windows zone as lines `NAME|STANDARD|DAYLIGHT|IANA NAMES`, one
    for each pair of abbreviations; first the one with CLDR's main name."""
    main, names = {}, {}
    for entry in xml.parse(path).getroot().iter("mapZone"):
        zone, listed = entry.get("other"), entry.get("type").split()
        if entry.get("territory") == "001":
            main[zone] = listed[0]
        names.setdefault(zone, set()).update(listed)
    for zone in sorted(names):
        lines = {}
        for name in sorted(names[zone], key=lambda n: (n != main[zone], n)):
            lines.setdefault(abbreviations(name, year), []).append(name)
        shown = zone[: -len(SUFFIX)] if zone.endswith(SUFFIX) else "=" + zone
        for (standard, daylight), listed in lines.items():
            yield f"{shown}|{standard}|{daylight}|{' '.join(listed)}"


def literal(lines):
    """The lines as C string literals, each ended by a NUL."""
    out = []
    for line in lines:
        pieces = [line[i : i + WIDTH] for i in range(0, len(line), WIDTH)]
        out += [f'    "{piece}"' for piece in pieces[:-1]] + [f'    "{pieces[-1]}\\0"']
    return "static const char win_zones[] =\n" + "\n".join(out) + ";\n"


def main():
    arguments = [a for a in sys.argv[1:] if a != "--check"]
    if len(arguments) != 2:
        sys.exit(__doc__)
    table = literal(rows(arguments[0], int(arguments[1])))
    source = RUNTIME.read_text()
    new = re.sub(r"static const char win_zones\[\] =\n.*?;\n", lambda _: table, source, count=1, flags=re.S)
    if "--check" in sys.argv:
        sys.exit(0 if new == source else "win_zones isn't what this makes: run it without --check")
    RUNTIME.write_text(new)


main()
