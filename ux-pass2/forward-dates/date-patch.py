"""Throwaway evidence patch: forward dates the demo never reaches.

Usage: python3 date-patch.py CHECKOUT [revert]
"""
import sys

root = sys.argv[1]
edits = [
    ("crates/fell/src/fixtures.rs", "Date: Nov 30, 2026, 10:16 AM", "Date: Tue, Dec 15, 2026 at 9:05 AM"),
    ("crates/fell/src/fixtures.rs", "Date: Nov 30, 2026, 4:05 PM", "Date: 30/11/2026 16:05"),
    ("crates/fell/src/fixtures.rs", "Date: Nov 24, 2026, 2:40 PM", "Date: Fri, Dec 18, 2026 at 1:05 AM"),
    ("crates/fell-render/fixtures/corpus/apple-forward.html", "17 November 2026 at 16:05:12 CET", "17 December 2026 at 16:05:12 CET"),
]
for path, a, b in edits:
    if len(sys.argv) > 2:
        a, b = b, a
    full = f"{root}/{path}"
    text = open(full).read()
    assert text.count(a) == 1, (path, a)
    open(full, "w").write(text.replace(a, b))
