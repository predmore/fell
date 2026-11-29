"""Alternate complete baseline and candidate passes in the same Sway session."""

from collections import defaultdict
from pathlib import Path
import json
import sys

from measure import measure

before, after, root, count = sys.argv[1:]
root = Path(root)
binaries = {"before": before, "after": after}
samples = {variant: defaultdict(list) for variant in binaries}

for index in range(1, int(count) + 1):
    variants = ("before", "after") if index % 2 else ("after", "before")
    for variant in variants:
        path = root / variant
        path.mkdir(parents=True, exist_ok=True)
        for name, values in measure(binaries[variant], path, index).items():
            samples[variant][name].extend(values)
        (path / "statistics.json").write_text(json.dumps(samples[variant], indent=2))
        print(f"Pass {index} {variant} collected", flush=True)
