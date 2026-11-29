#!/usr/bin/env python3
"""Compare release-build UI-thread CPU time in Fell's isolated Sway session."""

from collections import defaultdict
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time


def run(*command):
    subprocess.run(command, check=True, stdout=subprocess.DEVNULL)


def size(width):
    run("swaymsg", "-q", "output", "HEADLESS-1", "mode", f"{width}x900")
    time.sleep(0.45)


def keys(*args):
    run("wtype", "-s", "550", *args)
    time.sleep(0.32)


def read(path):
    if not path.exists():
        return []
    contents = path.read_text()
    return [json.loads(line) for line in contents[: contents.rfind("\n") + 1].splitlines()]


def frames(entries):
    return [entry for entry in entries if "cpu_ms" in entry and "frame_ms" in entry]


def after_rows(entries):
    start = next(i for i, entry in enumerate(entries) if entry.get("event") == "rows")
    return frames(entries[start + 1:])[0]["cpu_ms"]


def measure(binary, out, ordinal):
    log = out / f"sample-{ordinal}.jsonl"
    log.unlink(missing_ok=True)
    theme = Path.home() / ".local/share/omarchy/themes/tokyo-night"
    size(490)
    with tempfile.TemporaryDirectory(prefix="fell-164-") as root, (out / "fell.log").open("w") as err:
        env = os.environ | {
            **{f"XDG_{kind.upper()}_HOME": f"{root}/{kind}" for kind in ("config", "data", "state", "cache")},
            "FELL_DEMO_EXTRA": "45",
            "FELL_FRAME_LOG": str(log),
            "FELL_OMARCHY_THEME": str(theme),
            "FELL_REDUCE_MOTION": "0",
        }
        for key in ("FELL_STORE", "FELL_DRAFT_ROOT", "FELL_DRAFT_SOCK", "FELL_COMPOSE_INDEX"):
            env.pop(key, None)
        app = subprocess.Popen([binary, "--demo"], env=env, stdout=err, stderr=err)
        results = defaultdict(list)
        try:
            until = time.monotonic() + 30
            while time.monotonic() < until and app.poll() is None:
                contents = read(log)
                if any(entry.get("event") == "rows" for entry in contents) and frames(contents):
                    time.sleep(0.8)
                    break
                time.sleep(.05)
            else:
                raise RuntimeError(f"Fell did not display rows. See {err.name}")

            results["first rows"].append(after_rows(read(log)))
            keys("-d", "80", "jj")
            for attempt in range(7):
                keys("-k", "Return")
                # The list stays fully hidden after the opening animation.
                before = len(read(log))
                keys("-k", "Escape")
                sample = next(entry for entry in frames(read(log)[before:]) if entry["key"] == "escape")
                results["first escape" if attempt == 0 else "warm escape"].append(sample["cpu_ms"])

            # Resizing can schedule multiple paints. Take the peak UI-thread
            # CPU cost before the next action, including the new viewport.
            # Keep both repeat widths in one-pane mode, then test the split.
            widths = [(620, "new narrow width"), (490, "known narrow width")]
            widths += [(620, "known narrow width"), (490, "known narrow width")] * 2
            widths += [(1000, "open split"), (490, "close split")]
            for width, name in widths:
                before = len(read(log))
                size(width)
                results[name].append(max(frame["cpu_ms"] for frame in frames(read(log)[before:])))
            for attempt in range(3):
                for chord in ("gs", "gi"):
                    before = len(read(log))
                    keys(chord)
                    name = ("first " if attempt == 0 else "warm ") + chord
                    results[name].append(after_rows(read(log)[before:]))
            if ordinal == 1:
                run("grim", str(out / "tokyo-night.png"))
        finally:
            app.terminate()
            app.wait(timeout=10)
        return results


def main():
    binary, directory, repeat = sys.argv[1:]
    out = Path(directory)
    out.mkdir(parents=True, exist_ok=True)
    samples = defaultdict(list)
    for ordinal in range(1, int(repeat) + 1):
        for name, values in measure(binary, out, ordinal).items():
            samples[name].extend(values)
    (out / "statistics.json").write_text(json.dumps(samples, indent=2))
    for name, values in samples.items():
        print(f"{name}: {len(values)} samples", flush=True)


if __name__ == "__main__":
    main()
