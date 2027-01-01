#!/usr/bin/env python3
"""Writes test/grammar_test.rn from GRAMMAR.md, as crates/syntax/tests/grammar.rs
reads it: every ```rain block must parse without errors, and every
```rain-error CODE block must report CODE, and every ```rain block is
already in `rain fmt` style.

    python3 selfhost/syntax/gen_grammar_test.py   # from the repository root
"""
import os

here = os.path.dirname(os.path.abspath(__file__))
grammar = os.path.join(here, "..", "..", "GRAMMAR.md")


def rain_string(text):
    out = '"'
    i = 0
    while i < len(text):
        c = text[i]
        if c == "\\":
            out += "\\\\"
        elif c == '"':
            out += '\\"'
        elif c == "\n":
            out += "\\n"
        elif c == "\t":
            out += "\\t"
        elif c == "#" and text[i + 1:i + 2] == "{":
            out += "\\#"
        elif ord(c) < 0x20 or 0x202A <= ord(c) <= 0x202E or 0x2066 <= ord(c) <= 0x2069:
            out += "\\u{%x}" % ord(c)
        else:
            out += c
        i += 1
    return out + '"'


examples = []
current = None
for n, line in enumerate(open(grammar, encoding="utf-8").read().split("\n"), start=1):
    if current is None:
        if line.startswith("```rain"):
            rest = line[len("```rain"):].strip()
            expect = None
            if rest.startswith("-error"):
                expect = rest[len("-error"):].strip()
            if rest == "" or expect is not None:
                current = {"line": n, "expect": expect, "code": ""}
    elif line == "```":
        examples.append(current)
        current = None
    else:
        current["code"] += line + "\n"

out = [
    "# Generated from GRAMMAR.md by selfhost/syntax/gen_grammar_test.py; don't",
    "# edit by hand. The port of crates/syntax/tests/grammar.rs: every",
    "# ```rain block parses without errors and is in `rain fmt` style, and",
    "# every ```rain-error CODE block reports CODE.",
    "",
    "private def grammar_codes(src : String) : Array(String) = Syntax::Parser.parse(0, src).errors.map { |e| e.code.clone }",
    "",
    "private def grammar_fmt(src : String) : String",
    "  r = Syntax::Fmt.format_source(0, src)",
    "  return r if r.is_a?(String)",
    '  "rain fmt failed: #{r.message}"',
    "end",
    "",
    f'test "GRAMMAR.md has examples" do',
    f"  assert({len(examples)} >= 10)",
    "end",
]
for ex in examples:
    out.append("")
    if ex["expect"]:
        out.append(f'test "GRAMMAR.md:{ex["line"]} reports {ex["expect"]}" do')
        out.append(f'  assert(grammar_codes({rain_string(ex["code"])}).includes?("{ex["expect"]}"))')
    else:
        out.append(f'test "GRAMMAR.md:{ex["line"]} parses" do')
        out.append(f'  assert_eq(grammar_codes({rain_string(ex["code"])}), [] of String)')
        out.append(f'  assert_eq(grammar_fmt({rain_string(ex["code"])}), {rain_string(ex["code"])})')
    out.append("end")
with open(os.path.join(here, "test", "grammar_test.rn"), "w", encoding="utf-8") as f:
    f.write("\n".join(out) + "\n")
print(f"{len(examples)} examples")
