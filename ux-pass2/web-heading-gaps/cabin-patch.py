"""Throwaway evidence patch: give Ada's colourless Gmail cabin reply two headings.

Usage: python3 cabin-patch.py CHECKOUT [revert]
"""
import sys

path = sys.argv[1] + "/crates/fell/src/fixtures.rs"
text = open(path).read()
pairs = [
    (
        "A few things before we go:</div><ul>",
        "</div><h2>Before we go</h2><ul>",
    ),
    (
        "</ul><div>The map is below",
        "</ul><h2>Getting there</h2><div>The map is below",
    ),
]
if len(sys.argv) > 2:
    pairs = [(b, a) for a, b in pairs]
for a, b in pairs:
    assert text.count(a) == 1, a
    text = text.replace(a, b)
open(path, "w").write(text)
