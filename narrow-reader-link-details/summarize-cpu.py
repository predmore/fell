"""Compare keyed and row-reply frames from the two folder switch replays."""
import argparse
import json
from pathlib import Path
from statistics import median

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument("logs", type=Path, nargs=2)
parser.add_argument("--discard", type=int, default=0, help="warmup switches per key")
args = parser.parse_args()

for path in args.logs:
    samples = {"s": [], "i": []}
    events = [json.loads(line) for line in path.read_text().splitlines()]
    for index, frame in enumerate(events):
        key = frame.get("key")
        if key not in samples:
            continue

        # A read can land after the keyed frame or before it is drawn.
        before = events[index - 1] if index else {}
        if before.get("event") == "rows" and frame["t_ms"] - before["t_ms"] < 20:
            reply_frame = frame
        else:
            reply = next(
                (offset for offset in range(index + 1, len(events))
                 if events[offset]["t_ms"] - frame["t_ms"] < 250
                 and events[offset].get("event") == "rows"),
                None,
            )
            if reply is None:
                continue
            reply_frame = next((event for event in events[reply + 1:] if "frame_ms" in event), None)
            if reply_frame is None or reply_frame["t_ms"] - events[reply]["t_ms"] > 100:
                continue

        samples[key].append((frame["cpu_ms"], reply_frame["cpu_ms"], reply_frame is frame))

    for key, runs in samples.items():
        runs = runs[args.discard:]
        if not runs:
            continue
        keyed, replies, overlap = zip(*runs)
        print(f"{path.name} g{key}  n={len(runs)} "
              f"keyed={median(keyed):.2f} ms  reply={median(replies):.2f} ms  "
              f"keyed frames including the reply={sum(overlap)}")
