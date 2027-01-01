#!/usr/bin/env python3
# Writes src/diagnostics/codes.rn from crates/diagnostics/src/codes.rs, the
# Rust compiler's registry (the source of truth while Rust is the first
# compiler). Run from the repository root after adding a code there.
import re

s = open("crates/diagnostics/src/codes.rs").read()
body = s[s.index("codes! {") : s.index("#[cfg(test)]")]
items = re.findall(r'^\s*([ELR]\d{4}): (\w+), "((?:[^"\\]|\\.)*)";', body, re.M)
out = [
    "# Generated from crates/diagnostics/src/codes.rs by selfhost/diagnostics/gen_codes.py;",
    "# don't edit by hand. Every stable code, with its title: a code's",
    "# severity is its first letter (E an error, L a lint warning, R a",
    "# runtime panic).",
    "",
    "# The registry of diagnostic codes.",
    "#",
    "# ```rain",
    '# Codes.title("E0101") # => "syntax error"',
    '# Codes::E0101 # => "E0101"',
    "# ```",
    "module Codes",
]
out += [f'  {i} = "{i}"' for i, _, _ in items]
out += [
    "",
    "  # The one-line title of code `id` (`rain explain` with no argument),",
    "  # or nil for an unknown code.",
    "  #",
    "  # ```rain",
    '  # Codes.title("E9999").nil? # => true',
    "  # ```",
    "  def self.title(id : String) : String?",
    "    case id",
]
out += [f'    when "{i}" then "{t}"' for i, _, t in items]
out += ["    else", "      nil", "    end", "  end", "", "  # Every code, in order.", "  #", "  # ```rain", f"  # Codes.all.size # => {len(items)}", "  # ```"]
out += ["  def self.all : Array(String) = [" + ", ".join(f'"{i}"' for i, _, _ in items) + "]", "end"]
open("selfhost/diagnostics/src/diagnostics/codes.rn", "w").write("\n".join(out) + "\n")
