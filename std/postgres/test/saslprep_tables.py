#!/usr/bin/env python3
"""Writes std/postgres/saslprep_tables.rn: the character tables SASLprep needs.

    python3 std/postgres/test/saslprep_tables.py

The numbers are the Unicode Character Database's, version 3.2, which RFC
3454 is written for, and the RFC's own lists, as Python's `unicodedata` and
`stringprep` have them. A character Unicode added later is refused by
SASLprep, so later versions of the tables would change nothing.
"""

import os
import stringprep
import unicodedata

ucd = unicodedata.ucd_3_2_0
ALL = [c for c in range(0x110000) if not 0xD800 <= c < 0xE000]


def ranges(test):
    out, start = [], None
    for c in range(0x110001):
        good = c < 0x110000 and test(chr(c))
        if good and start is None:
            start = c
        elif not good and start is not None:
            out.append(f"{start:X}" if c - 1 == start else f"{start:X}-{c - 1:X}")
            start = None
    return out


def prohibited(c):
    return any(t(c) for t in (
        stringprep.in_table_c12, stringprep.in_table_c21_c22, stringprep.in_table_c3, stringprep.in_table_c4,
        stringprep.in_table_c5, stringprep.in_table_c6, stringprep.in_table_c7, stringprep.in_table_c8,
        stringprep.in_table_c9, stringprep.in_table_a1))


def decompositions():
    """Whole compatibility decompositions. A run of characters that each
    become one, all the same distance away, is one entry."""
    whole = []
    for c in ALL:
        if 0xAC00 <= c < 0xD7A4:
            continue
        d = ucd.normalize("NFKD", chr(c))
        if d != chr(c):
            whole.append((c, [ord(x) for x in d]))
    out, i = [], 0
    while i < len(whole):
        c, d = whole[i]
        n = 1
        while len(d) == 1 and i + n < len(whole) and whole[i + n] == (c + n, [d[0] + n]):
            n += 1
        out.append((f"{c:X}" if n == 1 else f"{c:X}-{c + n - 1:X}") + "=" + ",".join(f"{x:X}" for x in d))
        i += n
    return out


def classes():
    out, start = [], None
    kinds = [ucd.combining(chr(c)) if not 0xD800 <= c < 0xE000 else 0 for c in range(0x110000)] + [0]
    for c, k in enumerate(kinds):
        if start is not None and k != kinds[start]:
            out.append((f"{start:X}" if c - 1 == start else f"{start:X}-{c - 1:X}") + f"={kinds[start]:X}")
            start = None
        if start is None and k:
            start = c
    return out


def compositions():
    out = []
    for c in ALL:
        d = ucd.decomposition(chr(c))
        if not d or d[0] == "<" or 0xAC00 <= c < 0xD7A4:
            continue
        parts = d.split()
        if len(parts) == 2 and ucd.normalize("NFC", chr(c)) == chr(c):
            out.append(f"{int(parts[0], 16):X}+{int(parts[1], 16):X}={c:X}")
    return out


def constant(name, comment, entries):
    lines, line = [], ""
    for e in entries:
        if len(line) + len(e) + 1 > 5000:
            lines.append(line)
            line = ""
        line += " " + e
    lines.append(line)
    body = ",\n".join(f'  "{one}"' for one in lines)
    return f"# {comment}\nprivate {name} = [\n{body},\n]\n"


text = "\n".join([
    "# Written by std/postgres/test/saslprep_tables.py from Unicode 3.2 and RFC\n"
    "# 3454; don't edit it. Characters are hexadecimal numbers, `A-B` is all from\n"
    "# A to B, and entries go up; each has a space before it.\n",
constant("PREP_SPACES", "Spaces that become the ordinary one (table C.1.2).", ranges(stringprep.in_table_c12)),
    constant("PREP_NOTHING", "Characters that are left out (table B.1).", ranges(stringprep.in_table_b1)),
    constant("PREP_REFUSED", "Characters the result can't have (tables C.1.2 to C.9, and A.1).", ranges(prohibited)),
    constant("PREP_RIGHT", "Characters written from right to left (table D.1).", ranges(stringprep.in_table_d1)),
    constant("PREP_LEFT", "Characters written from left to right (table D.2).", ranges(stringprep.in_table_d2)),
    constant("PREP_PARTS", "What a character is made of, all the way down (compatibility\n# decomposition); in a run, the first one's.", decompositions()),
    constant("PREP_CLASSES", "Where combining marks go in order.", classes()),
    constant("PREP_PAIRS", "Two characters that make one.", compositions()),
])
path = os.path.dirname(os.path.dirname(os.path.abspath(__file__))) + "/saslprep_tables.rn"
with open(path, "w") as f:
    f.write(text)
print(len(text), "bytes")
