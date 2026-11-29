import json
from pathlib import Path
from statistics import median
import sys

before, after = [json.loads(Path(path).read_text()) for path in sys.argv[1:]]
print("| Frame | After ÷ before | Samples per build |")
print("| --- | ---: | ---: |")
for name in before:
    print(f"| {name} | {median(after[name]) / median(before[name]):.3f}× | {len(before[name])} |")
