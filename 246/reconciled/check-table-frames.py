"""Find an isolated loss of table ink in a 1000 px recording."""

from collections import Counter
from pathlib import Path
import subprocess
import sys


def table_ink(frame):
    counts = Counter(frame)
    midpoint = len(frame) // 2
    luminance = 0
    for shade, count in sorted(counts.items()):
        midpoint -= count
        if midpoint < 0:
            luminance = shade
            break
    return sum(count for shade, count in counts.items() if abs(shade - luminance) > 40)


for movie in map(Path, sys.argv[1:]):
    width, height = 520, 598
    frame_size = width * height
    raw = subprocess.check_output(
        [
            "ffmpeg", "-v", "error", "-i", str(movie), "-vf",
            f"crop={width}:{height}:450:240,format=gray,setpts=N",
            "-fps_mode", "passthrough", "-f", "rawvideo", "-",
        ],
        stderr=subprocess.DEVNULL,
    )
    assert len(raw) % frame_size == 0
    ink = [table_ink(raw[offset:offset + frame_size])
           for offset in range(0, len(raw), frame_size)]
    dips = [(index, left, value, right)
            for index, (left, value, right) in enumerate(zip(ink, ink[1:], ink[2:]), 1)
            if min(left, right) > 600 and value < 0.6 * min(left, right)]
    print(movie.parent.name, len(ink), "frames", dips or "no isolated drops")
