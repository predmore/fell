#!/usr/bin/env python3
"""Check that the Fell GUI's direct backend references only decrease."""

import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import sys


ROOT = Path(__file__).resolve().parents[1]
GUI = ROOT / "crates/fell"
ALLOWLIST = "scripts/service-boundary-allowlist.json"

# Skip comments and Rust literals, including raw strings and nested comments.
TRIVIA = re.compile(
    r'''//[^\n]*|/\*|(?:br|cr|r)(?P<hash>\#*)".*?"(?P=hash)|'''
    r'''[bc]?"(?:\\.|[^"\\])*"|b?'(?:\\(?:u\{[0-9a-fA-F_]+\}|x[0-9a-fA-F]{2}|.)|[^'\\\n])' ''',
    re.DOTALL | re.VERBOSE,
)
BLOCK = re.compile(r"/\*|\*/")
USES = re.compile(
    r"(?P<core>\bfell_core\b)|(?P<store>\bStore\b)|(?P<client>\bStoreClient\b)|"
    r"(?:\.|::)\s*(?P<closure>call(?:_background|_search|_search_completion|"
    r"_maintenance|_body_read)?)(?=\s*(?:::|\(\s*[^)\s]))"
)


def source_code(source):
    parts = []
    start = 0
    while match := TRIVIA.search(source, start):
        parts.extend((source[start:match.start()], " "))
        start = match.end()
        if match[0] == "/*":
            depth = 1
            for delimiter in BLOCK.finditer(source, start):
                depth += 1 if delimiter[0] == "/*" else -1
                if depth == 0:
                    start = delimiter.end()
                    break
            else:
                return "".join(parts)
    return "".join(parts) + source[start:]


def count_uses():
    uses = {}
    for path in sorted(GUI.rglob("*.rs")):
        counts = Counter(
            match.lastgroup for match in USES.finditer(source_code(path.read_text(encoding="utf-8")))
        )
        if counts:
            uses[path.relative_to(GUI).as_posix()] = dict(sorted(counts.items()))
    return uses


def increases(actual, limit):
    for path, counts in actual.items():
        for kind, count in counts.items():
            allowed = limit.get(path, {}).get(kind, 0)
            if count > allowed:
                yield f"{path}: {kind} {count} > {allowed}"


def base_allowlist(base):
    entry = subprocess.check_output(["git", "ls-tree", base, ALLOWLIST], cwd=ROOT)
    # The PR installing the check has no prior allowlist.
    if entry:
        return json.loads(subprocess.check_output(["git", "show", f"{base}:{ALLOWLIST}"], cwd=ROOT))
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--base", help="also compare the allowlist with this Git revision")
    mode.add_argument("--snapshot", action="store_true", help="print the current counts")
    args = parser.parse_args()
    actual = count_uses()
    if args.snapshot:
        entries = [f"  {json.dumps(path)}: {json.dumps(counts)}" for path, counts in actual.items()]
        print("{\n" + ",\n".join(entries) + "\n}")
        return 0

    limit = json.loads((ROOT / ALLOWLIST).read_text(encoding="utf-8"))
    errors = list(increases(actual, limit))
    if args.base and (base := base_allowlist(args.base)) is not None:
        errors.extend(f"allowlist grew: {error}" for error in increases(limit, base))
    for error in errors:
        print(f"Service boundary: {error}", file=sys.stderr)
    return int(bool(errors))


if __name__ == "__main__":
    sys.exit(main())
