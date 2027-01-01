#!/usr/bin/env python3
"""Writes random passwords and what SASLprep makes of them, by Python's own
tables, for the tests to compare: tests/fixtures/postgres/saslprep.txt.

    python3 std/postgres/test/saslprep_check.py
"""

import os
import random
import stringprep
import unicodedata

ucd = unicodedata.ucd_3_2_0


def prepared(text):
    if text.isascii():
        return text
    out = "".join(" " if stringprep.in_table_c12(c) else c for c in text if not stringprep.in_table_b1(c) or stringprep.in_table_c12(c))
    out = ucd.normalize("NFKC", out)
    refused = any(t(c) for c in out for t in (
        stringprep.in_table_a1, stringprep.in_table_c12, stringprep.in_table_c21_c22, stringprep.in_table_c3,
        stringprep.in_table_c4, stringprep.in_table_c5, stringprep.in_table_c6, stringprep.in_table_c7,
        stringprep.in_table_c8, stringprep.in_table_c9))
    if out and any(map(stringprep.in_table_d1, out)):
        refused |= any(map(stringprep.in_table_d2, out)) or not (stringprep.in_table_d1(out[0]) and stringprep.in_table_d1(out[-1]))
    return text if refused or not out else out


dice = random.Random(4013)
known = [chr(c) for c in range(0x110000) if not 0xD800 <= c < 0xE000 and not stringprep.in_table_a1(chr(c)) and not 0xE000 <= c < 0xF900 and c < 0xF0000]
moving = [c for c in known if ucd.normalize("NFKC", c) != c or ucd.combining(c)]
marks = [c for c in known if ucd.combining(c)]
lines = []
# Every character that changes, one by one, then mixtures.
for c in moving:
    lines.append(c)
for _ in range(6000):
    pick = [known, moving, marks, "abcAEIOUaeiou", [chr(c) for c in range(0x1100, 0x11FF) if chr(c) in known], ["\u05d0", "\u0628", "1"]]
    lines.append("".join(dice.choice(dice.choice(pick)) for _ in range(dice.randint(1, 8))))
path = os.path.dirname(os.path.abspath(__file__)) + "/../../../tests/fixtures/postgres/saslprep.txt"
with open(path, "w") as f:
    for text in lines:
        f.write(text.encode().hex() + " " + prepared(text).encode().hex() + "\n")
print(len(lines), "passwords")
